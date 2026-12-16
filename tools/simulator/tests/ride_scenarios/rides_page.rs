//! RIDES from Home: two recorded rides listed newest first, one opened, and
//! deleted after DELETE RIDE?; it stays gone from the list and from the
//! phone's listing after turning off and on.
use super::*;
use device_api::server::Method;

#[test]
fn a_deleted_ride_leaves_rides_and_the_phone_and_stays_gone_after_turning_off() {
    let mut sim = bulk_rider();
    sim.init_bulk();
    sim.format_files();
    sim.pair(&["HEART RATE", "POWER"]);
    ride(&mut sim, minutes(10), 24.0, 180.0);
    ride(&mut sim, minutes(20), 30.0, 220.0);
    assert_eq!(phone_rides(&mut sim), [2, 1], "the phone lists both");

    sim.open_rides_page();
    read(&mut sim);
    let rows = sim.screen().text();
    let newest = rows.find("0:20:00  10.00 km").expect(&rows);
    let older = rows.find("0:10:00  4.00 km").expect(&rows);
    assert!(newest < older, "newest first:\n{rows}");
    sim.checkpoint("RIDES lists both rides, newest first");

    // MOVE walks the rows and wraps; ACT opens the focused one.
    sim.press(Role::Move);
    sim.press(Role::Move);
    sim.press(Role::Act);
    assert_eq!(sim.vana_page(), "rides");
    sim.expect_text("AVG POWER");
    sim.expect_text("220 W");
    sim.checkpoint("the newest ride's numbers");

    // ACT asks first; BACK keeps the ride.
    sim.press(Role::Act);
    sim.expect_text("Delete ride?");
    sim.checkpoint("DELETE RIDE? asks first");
    sim.press(Role::Back);
    sim.expect_text("AVG POWER");
    sim.press(Role::Act);
    sim.expect_text("Delete ride?");
    sim.press(Role::Act);
    sim.advance(seconds(1));
    let rows = sim.screen().text();
    assert!(
        !rows.contains("0:20:00") && rows.contains("0:10:00  4.00 km"),
        "{rows}"
    );
    sim.checkpoint("the deleted ride is gone from RIDES");
    assert!(sim.file("hidden-rides.dat").is_some(), "kept on the card");

    // Turned off from Home's power sheet, and on again.
    sim.press(Role::Back);
    assert!(sim.on_home(), "{}", sim.screen().text());
    sim.press(Role::Back);
    sim.press(Role::Act);
    sim.advance(seconds(2));
    assert!(sim.is_off(), "turned off");
    sim.turn_on();
    sim.open_rides_page();
    read(&mut sim);
    let rows = sim.screen().text();
    assert!(
        !rows.contains("0:20:00") && rows.contains("0:10:00  4.00 km"),
        "{rows}"
    );
    sim.checkpoint("still gone after turning off and on");
    sim.press(Role::Back);
    assert_eq!(phone_rides(&mut sim), [1], "the phone no longer lists it");
}

#[test]
fn on_a_card_never_initialized_a_deleted_ride_stays_gone_after_turning_off() {
    let mut sim = bulk_rider();
    sim.pair(&["HEART RATE", "POWER"]);
    ride(&mut sim, minutes(10), 24.0, 180.0);
    ride(&mut sim, minutes(20), 30.0, 220.0);
    assert_eq!(phone_rides(&mut sim), [2, 1], "the phone lists both");
    assert!(hidden_erased(&sim), "nothing hidden yet");

    delete_newest(&mut sim);
    assert!(!sim.screen().text().contains("NOT DELETED"));
    sim.checkpoint("deleted without a FILES store");
    assert!(!hidden_erased(&sim), "kept in internal flash");

    sim.press(Role::Back);
    assert!(sim.on_home(), "{}", sim.screen().text());
    sim.press(Role::Back);
    sim.press(Role::Act);
    sim.advance(seconds(2));
    assert!(sim.is_off(), "turned off");
    sim.turn_on();
    expect_only_the_older_ride(&mut sim);
    sim.checkpoint("still gone after turning off and on");
    sim.press(Role::Back);
    assert_eq!(phone_rides(&mut sim), [1], "the phone no longer lists it");

    sim.power_loss();
    expect_only_the_older_ride(&mut sim);
    sim.press(Role::Back);
    assert_eq!(phone_rides(&mut sim), [1], "and after a power loss");
}

/// From Home: open RIDES and delete the newest ride, ACT on its row, ACT on
/// its numbers, ACT on DELETE RIDE?, and see only the older ride left.
fn delete_newest(sim: &mut Sim) {
    sim.open_rides_page();
    read(sim);
    sim.press(Role::Act);
    sim.expect_text("220 W");
    sim.press(Role::Act);
    sim.expect_text("Delete ride?");
    sim.press(Role::Act);
    sim.advance(seconds(1));
    let rows = sim.screen().text();
    assert!(
        !rows.contains("0:20:00") && rows.contains("0:10:00"),
        "{rows}"
    );
}

/// From Home: RIDES lists the older ride and not the newest.
fn expect_only_the_older_ride(sim: &mut Sim) {
    sim.open_rides_page();
    read(sim);
    let rows = sim.screen().text();
    assert!(
        !rows.contains("0:20:00") && rows.contains("0:10:00"),
        "{rows}"
    );
}

/// Whether the internal region that keeps deleted rides is still erased.
fn hidden_erased(sim: &Sim) -> bool {
    let (_, flash) = sim.device.media.image().expect("memory media");
    flash.hidden.iter().all(|&byte| byte == 0xff)
}

/// Ride for `duration` from Home, end the ride and return to Home.
fn ride(sim: &mut Sim, duration: u64, speed_kmh: f64, power_w: f64) {
    sim.start_ride();
    sim.ride_at(speed_kmh, power_w, 140.0, 88.0);
    sim.advance(duration);
    sim.stop_ride();
    sim.done();
}

/// Wait for RIDES to finish reading the journals.
fn read(sim: &mut Sim) {
    for _ in 0..50 {
        if !sim.screen().text().contains("Reading rides") {
            return;
        }
        sim.advance(100);
    }
    panic!("RIDES never finished reading");
}

/// The ride numbers `/api/activities` lists, in order.
fn phone_rides(sim: &mut Sim) -> Vec<u32> {
    sim.connect_phone();
    for _ in 0..50 {
        let (status, body) = sim.phone_request(Method::Get, "/api/activities", b"");
        assert_eq!(status, 200, "{body}");
        if body.contains(r#""indexing":false"#) {
            sim.disconnect_phone();
            return body
                .split(r#""ride":"#)
                .skip(1)
                .map(|rest| rest[..rest.find(',').unwrap()].parse().unwrap())
                .collect();
        }
        sim.advance(seconds(1));
    }
    panic!("the phone's listing never finished indexing");
}

#[test]
fn with_todays_workout_rides_is_the_last_stop_on_home() {
    let mut sim = rider();
    sim.load_workout(&vana_domain::workout::fixtures::FTP_TWENTY);
    sim.advance(seconds(1));
    sim.checkpoint("Home with today's workout: PROFILE and RIDES under Just ride");
    sim.open_rides_page();
    read(&mut sim);
    sim.expect_text("No rides yet");
    sim.checkpoint("RIDES before the first ride");
    sim.press(Role::Back);
    assert!(sim.on_home(), "{}", sim.screen().text());
}
