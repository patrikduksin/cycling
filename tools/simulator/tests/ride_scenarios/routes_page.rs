use super::*;
use device_api::server::Method;

/// A card ready for courses, and the phone connected to add them.
fn rider_with_a_card() -> Sim {
    let mut sim = bulk_rider();
    sim.init_bulk();
    sim.format_files();
    sim
}

/// Add `names` to the library from the phone, each a copy of the loop.
fn add_routes(sim: &mut Sim, names: &[&str]) {
    sim.connect_phone();
    for name in names {
        let gpx = gpx_through(name, &COURSE_LOOP);
        let (status, body) = sim.phone_request(Method::Put, "/api/courses", gpx.as_bytes());
        assert_eq!(status, 201, "{body}");
    }
    sim.disconnect_phone();
    sim.advance(seconds(1));
}

#[track_caller]
fn back_home(sim: &mut Sim) {
    sim.press(Role::Back);
    assert!(sim.on_home(), "{}", sim.screen().text());
}

/// ROUTES lists what the library keeps, says how to add routes when it
/// keeps none, and counts them against the five there may be.
#[test]
fn routes_lists_none_three_and_five_routes_from_home() {
    let mut sim = rider_with_a_card();
    for _ in 0..shell_simulator::sim::HOME_STOPS {
        let (_, status) = sim.command("RIDE STATUS");
        let field = |name| status_field(&status, name).parse::<usize>().ok();
        if field("home_cursor")
            .zip(field("home_stops"))
            .is_some_and(|(at, n)| at + 1 == n)
        {
            break;
        }
        sim.press(Role::Move);
    }
    sim.checkpoint("Home with ROUTES focused");
    sim.open_routes_page();
    let text = sim.screen().text();
    assert!(
        text.contains("No routes yet") && text.contains("0/5"),
        "{text}"
    );
    sim.checkpoint("ROUTES with no routes");
    back_home(&mut sim);

    add_routes(&mut sim, &["morning loop", "col du lac", "lakeside"]);
    sim.open_routes_page();
    let text = sim.screen().text();
    assert!(text.contains("3/5") && text.contains("LAKESIDE"), "{text}");
    sim.checkpoint("ROUTES with three routes");
    back_home(&mut sim);

    add_routes(&mut sim, &["hill repeats", "river road"]);
    sim.open_routes_page();
    let text = sim.screen().text();
    assert!(
        text.contains("5/5") && text.contains("RIVER ROAD"),
        "{text}"
    );
    sim.checkpoint("ROUTES with five routes");
}

/// A route opened from ROUTES shows the way to its start; RIDE loads it
/// and starts the ride, and until the rider joins it Main points to the
/// start and the map rings it.
#[test]
fn riding_a_route_points_to_its_start_until_it_is_joined() {
    let course = gpx_through("cerro loop", &COURSE_LOOP);
    let mut sim = with_a_course(&course);
    let approach: Vec<(f64, f64)> = [(0.0, -2_300.0)].into_iter().chain(COURSE_LOOP).collect();
    sim.ride_route(Route::from_gpx(&gpx_through("approach", &approach)).unwrap());
    sim.pair(&["POWER METER", "SPEED/CAD"]);
    sim.ride_at(25.0, 180.0, 0.0, 85.0);
    sim.wait_for("GPS", seconds(5)).ok();

    sim.open_routes_page();
    sim.press(Role::Act);
    let text = sim.screen().text();
    assert!(
        text.contains("CERRO LOOP") && text.contains("TO START"),
        "{text}"
    );
    sim.checkpoint("a route's detail");

    sim.press(Role::Act);
    sim.wait_for("RECORDING", seconds(3)).unwrap();
    assert_eq!(sim.ride_page_name().as_deref(), Some("ride/main"));
    sim.advance(seconds(4));
    sim.checkpoint("Main points to the start");
    ride_page(&mut sim, "ride/map");
    sim.checkpoint("the map rings the start");
    ride_page(&mut sim, "ride/main");

    ride_until_shown(&mut sim, "FOLLOWING COURSE", 2_600.0);
    sim.advance(seconds(6));
    sim.checkpoint("following: no pointer to the start");
}

/// The end of a library course is a short ROUTE COMPLETE note with the
/// course's distance and time under it, and the ride records on.
#[test]
fn the_end_of_a_route_is_a_short_note_and_the_ride_records_on() {
    let course = gpx_through("short", &[(0.0, 0.0), (0.0, 800.0)]);
    let mut sim = with_a_course(&course);
    let ride = gpx_through("past its end", &[(0.0, 0.0), (0.0, 1_200.0)]);
    sim.ride_route(Route::from_gpx(&ride).unwrap());
    sim.pair(&["POWER METER", "SPEED/CAD"]);
    sim.ride_at(25.0, 180.0, 0.0, 85.0);
    sim.start_ride();
    ride_until_shown(&mut sim, "FOLLOWING COURSE", 150.0);
    ride_until_shown(&mut sim, "ROUTE COMPLETE", 1_000.0);
    let text = sim.screen().text();
    assert!(
        text.contains("0.8 KM · "),
        "the course's distance and time under the words:\n{text}"
    );
    sim.checkpoint("ROUTE COMPLETE");
    sim.advance(4_000);
    assert!(sim.screen().contains("ROUTE COMPLETE"), "for 5 s");
    assert!(sim.screen().contains("0.8 KM · "), "both lines");
    sim.advance(1_100);
    let text = sim.screen().text();
    assert!(
        !text.contains("ROUTE COMPLETE") && !text.contains("0.8 KM") && !text.contains("ARRIVED"),
        "{text}"
    );
    let (_, status) = sim.command("RIDE STATUS");
    assert_eq!(status_field(&status, "state"), "recording", "{status}");
    sim.stop_ride();
}
