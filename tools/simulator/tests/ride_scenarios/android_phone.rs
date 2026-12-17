use super::*;
use device_api::server::Method;

/// The Android phone uses the bond the phone page already offers, then
/// reads status. Neither the page nor the link names the phone's platform.
#[test]
fn an_android_phone_pairs_and_reads_status() {
    let mut sim = rider();
    paired(&mut sim);
    let (status, body) = sim.phone_request(Method::Get, "/api/status", b"");
    assert_eq!(status, 200, "{body}");
}

/// Over the paired link the phone lists two rides, deletes the newest, no
/// longer lists it, and sets the rider's profile, which PROFILE shows.
#[test]
fn the_phone_deletes_a_ride_and_sets_the_profile_the_device_shows() {
    let mut sim = bulk_rider();
    sim.pair(&["HEART RATE", "POWER"]);
    ride(&mut sim, minutes(10), 180.0);
    ride(&mut sim, minutes(20), 220.0);
    paired(&mut sim);
    sim.advance(seconds(4));
    assert!(sim.on_home(), "{}", sim.screen().text());

    let listed = listing(&mut sim);
    assert_eq!(rides(&listed), [2, 1], "{listed}");
    assert!(listed.contains(r#""avg_power":220,"#), "{listed}");
    for field in [r#""np":"#, r#""avg_hr":"#, r#""ascent_m":"#] {
        assert!(listed.contains(field), "{field}: {listed}");
    }
    let id = listed.split(r#""id":""#).nth(1).unwrap();
    let id = &id[..id.find('"').unwrap()];
    let path = format!("/api/activities/{id}");
    let (status, body) = sim.phone_request(Method::Delete, &path, b"");
    assert_eq!(status, 202, "{body}");
    assert_eq!(body, format!(r#"{{"hidden":"{id}"}}"#));
    let listed = listing(&mut sim);
    assert_eq!(rides(&listed), [1], "{listed}");
    let (status, body) = sim.phone_request(Method::Delete, &path, b"");
    assert_eq!(status, 404, "{body}");

    let set = r#"{"age":41,"weight_kg":72,"ftp":280,"lthr":161,"max_hr":179}"#;
    let asked = "/api/profile?age=41&weight_kg=72&ftp=280";
    let (status, body) = sim.phone_request(Method::Put, asked, b"");
    assert_eq!((status, body.as_str()), (200, set));
    let (status, body) = sim.phone_request(Method::Get, "/api/profile", b"");
    assert_eq!((status, body.as_str()), (200, set));

    sim.open_profile_page();
    sim.expect_text("280 W");
    sim.expect_text("72 KG");
    sim.expect_text("MAX HR 179");
    sim.checkpoint("PROFILE with the phone's FTP, weight and age");
}

/// The phone's sync sends its offset with the time: Home reads the phone's
/// local time instead of Santiago's, and keeps it through a restart.
#[test]
fn the_phones_offset_sets_the_time_home_reads() {
    let mut sim = rider();
    sim.set_gps_clock(16 * 3600, (21, 12, 26));
    paired(&mut sim);
    sim.advance(seconds(4));
    assert!(sim.on_home(), "{}", sim.screen().text());
    sim.expect_text("1:00");
    sim.expect_no_text("11:0");
    let unix_ms = unix_seconds(*b"211226", *b"160000").unwrap() as u64 * 1000;
    let asked = format!("/api/time?unix_ms={unix_ms}&offset_min=-300");
    let (status, body) = sim.phone_request(Method::Put, &asked, b"");
    assert_eq!(status, 204, "{body}");
    sim.advance(seconds(1));
    sim.expect_text("11:0");
    sim.checkpoint("home at 16:00 UTC in the phone's UTC-5");
    sim.advance(seconds(3));
    sim.crash();
    sim.wait_usable();
    sim.expect_text("11:0");
}

/// From the phone page, the phone confirms the digits and holds the bond.
fn paired(sim: &mut Sim) {
    sim.wait_usable();
    sim.open_phone_page();
    sim.expect_text("Open VANA on phone");
    sim.iphone_confirms();
    sim.advance(seconds(1));
    sim.iphone_bonds();
    sim.wait_for("Phone paired", seconds(5)).unwrap();
}

/// Ride for `duration` at `power_w` from Home, end the ride and return.
fn ride(sim: &mut Sim, duration: u64, power_w: f64) {
    sim.start_ride();
    sim.ride_at(30.0, power_w, 140.0, 88.0);
    sim.advance(duration);
    sim.stop_ride();
    sim.done();
}

/// `/api/activities` once both journals are read.
fn listing(sim: &mut Sim) -> String {
    for _ in 0..50 {
        let (status, body) = sim.phone_request(Method::Get, "/api/activities", b"");
        assert_eq!(status, 200, "{body}");
        if body.contains(r#""indexing":false"#) {
            return body;
        }
        sim.advance(seconds(1));
    }
    panic!("the phone's listing never finished indexing");
}

/// The ride numbers a listing holds, in order.
fn rides(listed: &str) -> Vec<u32> {
    listed
        .split(r#""ride":"#)
        .skip(1)
        .map(|rest| rest[..rest.find(',').unwrap()].parse().unwrap())
        .collect()
}
