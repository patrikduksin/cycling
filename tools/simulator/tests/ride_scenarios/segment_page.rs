use super::*;
use device_api::server::Method;

/// A rider heads north out of Santiago with two starred climbs up the road:
/// ALTO DEL NARANJO from 400 m, whose best they beat, and CUESTA LARGA
/// from 1.8 km, whose best is out of reach at 24 km/h.
fn rider_with_two_climbs() -> Sim {
    let mut sim = Sim::new();
    sim.fit_bulk(Presence::Ready);
    let mut sim = equip(sim.boot());
    sim.init_bulk();
    sim.format_files();
    sim.connect_phone();
    for (id, name, pr_ms, from) in [
        (1234, "Alto+del+Naranjo", 180_000, 400.0),
        (5678, "Cuesta+Larga", 120_000, 1_800.0),
    ] {
        let climb = climb_gpx(name, from, 1_000.0, 60.0);
        let (status, body) = sim.phone_request(
            Method::Put,
            &format!("/api/segments/{id}?name={name}&pr_ms={pr_ms}"),
            climb.as_bytes(),
        );
        assert_eq!(status, 201, "{body}");
    }
    sim.disconnect_phone();
    sim.advance(seconds(1));
    sim.ride_route(Route::from_gpx(&gpx_through("north", &[(0.0, 0.0), (0.0, 3_200.0)])).unwrap());
    sim.pair(&["POWER METER", "SPEED/CAD"]);
    sim.ride_at(24.0, 200.0, 0.0, 85.0);
    sim.start_ride();
    sim
}

/// A climb due north from `from` metres for `length`, rising `rise` metres,
/// steeper towards the top.
fn climb_gpx(name: &str, from: f64, length: f64, rise: f64) -> String {
    let start = Point::new(-33.45, -70.66);
    let points: Vec<_> = (0..=(length / 10.0) as usize)
        .map(|step| {
            let along = step as f64 * 10.0;
            let t = along / length;
            let point = Point::new(start.lat + (from + along) / 111_195.0, start.lon);
            let ele = Some(600.0 + rise * t * t);
            (Point { ele, ..point }, None)
        })
        .collect();
    shell_simulator::route::to_gpx(name, &points)
}

/// The engine's state as the terminal reports it.
fn state(sim: &mut Sim) -> String {
    status_field(&sim.command("SEGMENT").1, "state")
}

/// The offer comes up before the first climb; START arms it and opens its
/// page, which times the attempt from the line, pages away and back, and
/// leaves NEW PR in the toast band at the top. The second climb is started
/// the same way and ridden behind its best.
#[test]
fn start_times_the_segment_on_its_page_and_the_finish_leaves_a_note() {
    let mut sim = rider_with_two_climbs();
    let offered = ride_until_shown(&mut sim, "Segment ahead", 400.0);
    assert!((240.0..320.0).contains(&offered), "offered at {offered} m");
    let screen = sim.screen();
    assert!(screen.contains("ALTO DEL NARANJO"), "{}", screen.text());
    assert!(screen.contains("DISCARD") && screen.contains("START"));
    assert!(screen.contains("3:00"), "the PR: {}", screen.text());
    sim.checkpoint("segment offer");

    sim.press(Role::Act);
    sim.advance(seconds(1));
    assert_eq!(state(&mut sim), "armed");
    let screen = sim.screen();
    assert!(!screen.contains("Segment ahead"), "{}", screen.text());
    assert!(screen.contains("Starts at the line"), "{}", screen.text());
    assert!(screen.contains("To go"), "{}", screen.text());

    ride_to(&mut sim, 900.0);
    assert_eq!(state(&mut sim), "active");
    let screen = sim.screen();
    assert!(
        screen.contains("ahead"),
        "beats a 3:00 best: {}",
        screen.text()
    );
    sim.checkpoint("segment ahead");

    // MOVE pages away from the attempt and round the deck back to it.
    sim.press(Role::Move);
    assert!(!sim.screen().contains("To go"), "{}", sim.screen().text());
    for _ in 0..3 {
        sim.press(Role::Move);
    }
    assert!(sim.screen().contains("To go"), "{}", sim.screen().text());

    ride_until_shown(&mut sim, "NEW PR", 1_500.0);
    assert_eq!(state(&mut sim), "finished");
    let screen = sim.screen();
    assert!(screen.contains("PR 3:00"), "{}", screen.text());
    assert!(!screen.contains("To go"), "the page leaves the deck");
    sim.checkpoint("segment summary");

    ride_until_shown(&mut sim, "Segment ahead", 1_800.0);
    assert!(sim.screen().contains("CUESTA LARGA"));
    sim.press(Role::Act);
    ride_to(&mut sim, 2_300.0);
    let screen = sim.screen();
    assert!(
        screen.contains("behind"),
        "trails a 2:00 best: {}",
        screen.text()
    );
    sim.checkpoint("segment behind");
    ride_until_shown(&mut sim, "SEGMENT 2:", 2_900.0);
    assert!(sim.screen().contains("PR 2:00"), "{}", sim.screen().text());
    sim.stop_ride();
}

/// DISCARD over MOVE and BACK both drop the offer, and that segment is not
/// offered again this ride.
#[test]
fn move_or_back_discards_the_offer_for_the_ride() {
    let mut sim = rider_with_two_climbs();
    ride_until_shown(&mut sim, "Segment ahead", 400.0);
    sim.press(Role::Move);
    assert!(!sim.screen().contains("Segment ahead"));
    assert_eq!(state(&mut sim), "idle");
    while sim.world().distance_m < 1_500.0 {
        sim.advance(seconds(1));
        assert!(!sim.screen().contains("Segment ahead"), "offered again");
    }
    ride_until_shown(&mut sim, "CUESTA LARGA", 1_800.0);
    sim.press(Role::Back);
    assert!(!sim.screen().contains("Segment ahead"));
    assert_eq!(state(&mut sim), "idle");
    ride_to(&mut sim, 2_300.0);
    assert_eq!(state(&mut sim), "idle", "never timed");
    sim.stop_ride();
}

/// Left alone, the offer goes once the rider is past the start, and the
/// ride page shows again.
#[test]
fn an_ignored_offer_goes_past_the_start() {
    let mut sim = rider_with_two_climbs();
    ride_until_shown(&mut sim, "Segment ahead", 400.0);
    while sim.screen().contains("Segment ahead") {
        sim.advance(seconds(1));
        assert!(
            sim.world().distance_m < 500.0,
            "still offered past the line"
        );
    }
    assert_eq!(state(&mut sim), "idle");
    assert!(!sim.screen().contains("To go"));
    sim.stop_ride();
}
