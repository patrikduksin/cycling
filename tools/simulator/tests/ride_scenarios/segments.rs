use super::*;
use device_api::server::Method;

/// A rider starts north of Santiago with two starred segments on the
/// device: a climb 1 km up the road ahead and one a street over. The climb
/// is offered as the road nears it, accepted from the terminal, and timed
/// to its end against the rider's best.
#[test]
fn a_segment_is_offered_accepted_and_timed_to_its_end() {
    let mut sim = Sim::new();
    sim.fit_bulk(Presence::Ready);
    let mut sim = equip(sim.boot());
    sim.init_bulk();
    sim.format_files();
    sim.connect_phone();
    let climb = gpx_through("Alto", &[(0.0, 400.0), (0.0, 1_400.0)]);
    let (status, body) = sim.phone_request(
        Method::Put,
        "/api/segments/1234?name=Alto+del+Naranjo&pr_ms=180000",
        climb.as_bytes(),
    );
    assert_eq!(status, 201, "{body}");
    let street = gpx_through("Street", &[(600.0, 0.0), (600.0, 800.0)]);
    let (status, body) = sim.phone_request(Method::Put, "/api/segments/99", street.as_bytes());
    assert_eq!(status, 201, "{body}");
    let (_, listed) = sim.phone_request(Method::Get, "/api/segments", b"");
    assert!(
        listed.starts_with(
            r#"{"store":"kept","max":100,"segments":[{"id":"1234","name":"ALTO DEL NARANJO""#
        ),
        "{listed}"
    );
    sim.disconnect_phone();
    sim.advance(seconds(1));
    assert_eq!(
        sim.command("SEGMENT"),
        ("OK", String::from("store=kept segments=2 state=idle"))
    );

    sim.ride_route(Route::from_gpx(&gpx_through("north", &[(0.0, 0.0), (0.0, 2_000.0)])).unwrap());
    sim.pair(&["POWER METER", "SPEED/CAD"]);
    sim.ride_at(24.0, 200.0, 0.0, 85.0);
    sim.start_ride();
    let offered = loop {
        sim.advance(seconds(1));
        let (_, status) = sim.command("SEGMENT");
        if status.contains("state=offered") {
            break sim.world().distance_m;
        }
        assert!(sim.world().distance_m < 400.0, "never offered: {status}");
    };
    assert!((240.0..300.0).contains(&offered), "offered at {offered} m");
    let (_, status) = sim.command("SEGMENT");
    assert!(status.contains("id=1234 name=ALTO_DEL_NARANJO"), "{status}");
    assert_eq!(sim.command("SEGMENT ACCEPT").0, "ACCEPTED");
    let (_, status) = sim.command("SEGMENT");
    assert!(
        status.contains("state=armed"),
        "waits for the line: {status}"
    );

    ride_to(&mut sim, 900.0);
    let (_, status) = sim.command("SEGMENT");
    assert!(status.contains("state=active"), "{status}");
    let along = word(&status, "along_m=");
    assert!((450..550).contains(&along), "{status}");
    let delta = word(&status, "delta_ms=");
    assert!(delta < 0, "ahead of a 20 km/h best: {status}");

    ride_to(&mut sim, 1_440.0);
    let (_, status) = sim.command("SEGMENT");
    assert!(status.contains("state=finished"), "{status}");
    let elapsed = word(&status, "elapsed_ms=");
    assert!(
        (145_000..156_000).contains(&elapsed),
        "1 km at 24 km/h: {status}"
    );
    let distance = word(&status, "distance_m=");
    assert!((990..1_010).contains(&distance), "{status}");
    assert_eq!(word(&status, "pr_delta_ms="), elapsed - 180_000, "{status}");
    sim.stop_ride();
}

#[track_caller]
fn word(status: &str, key: &str) -> i64 {
    let (_, rest) = status
        .split_once(key)
        .unwrap_or_else(|| panic!("{key} in {status}"));
    rest.split(' ').next().unwrap().parse().unwrap()
}
