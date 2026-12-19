//! Five rides on an initialized card, all synced to the phone: the device
//! keeps the newest three on RIDES and in the phone's listing, through a
//! restart, and a sixth ride pushes out the oldest of them once the phone
//! holds it.
use super::*;
use device_api::server::Method;

/// The clock a FIT download of an undated ride asks for.
const START: &str = "start=1700000000";

#[test]
fn the_device_keeps_the_newest_three_card_rides_the_phone_holds() {
    let mut sim = bulk_rider();
    sim.init_bulk();
    sim.format_files();
    sim.pair(&["HEART RATE", "POWER"]);
    for minute in 1..=5 {
        ride(&mut sim, minutes(minute));
    }
    assert_eq!(phone_rides(&mut sim), [5, 4, 3, 2, 1]);
    expect_rides(&mut sim, &[5, 4, 3, 2, 1]);
    sim.press(Role::Back);

    sync(&mut sim);
    assert!(sim.file("phone-rides.dat").is_some(), "kept on the card");
    assert_eq!(phone_rides(&mut sim), [5, 4, 3]);
    expect_rides(&mut sim, &[5, 4, 3]);
    sim.checkpoint("RIDES keeps the newest three once the phone holds them all");
    sim.press(Role::Back);

    sim.power_loss();
    expect_rides(&mut sim, &[5, 4, 3]);
    sim.checkpoint("still three after a power loss");
    sim.press(Role::Back);
    assert_eq!(phone_rides(&mut sim), [5, 4, 3], "and the phone's listing");

    ride(&mut sim, minutes(6));
    assert_eq!(phone_rides(&mut sim), [6, 5, 4], "ride 3 is on the phone");
    expect_rides(&mut sim, &[6, 5, 4]);
}

/// Ride for `duration` from Home, end the ride and return to Home.
fn ride(sim: &mut Sim, duration: u64) {
    sim.start_ride();
    sim.ride_at(30.0, 200.0, 140.0, 88.0);
    sim.advance(duration);
    sim.stop_ride();
    sim.done();
}

/// RIDES counts exactly the rides of these numbers, each a ride of that
/// many minutes, and shows the first four of them newest first.
fn expect_rides(sim: &mut Sim, numbers: &[u64]) {
    sim.open_rides_page();
    for _ in 0..50 {
        if !sim.screen().text().contains("Reading rides") {
            break;
        }
        sim.advance(100);
    }
    let rows = sim.screen().text();
    let count = format!("1 of {}", numbers.len());
    assert_eq!(rows.contains(&count), numbers.len() > 4, "{rows}");
    let visible = &numbers[..numbers.len().min(4)];
    let at: Vec<Option<usize>> = (1..=6)
        .map(|minute| rows.find(&format!("0:{minute:02}:00")))
        .collect();
    for minute in 1..=6u64 {
        let shown = at[minute as usize - 1].is_some();
        assert_eq!(shown, visible.contains(&minute), "ride {minute}:\n{rows}");
    }
    let order: Vec<usize> = visible
        .iter()
        .map(|n| at[*n as usize - 1].unwrap())
        .collect();
    assert!(order.is_sorted(), "newest first:\n{rows}");
}

/// The phone's sync over a Wi-Fi session: download every listed ride and
/// confirm each by its receipt and its file's CRC.
fn sync(sim: &mut Sim) {
    sim.connect_phone();
    for id in listed(sim, r#""id":""#, '"') {
        let path = format!("/api/activities/{id}.fit?{START}");
        let (status, head, fit) = sim.phone_exchange(Method::Get, &path, b"");
        assert_eq!(status, 200, "{id}: {head}");
        let receipt = head
            .lines()
            .find_map(|line| line.strip_prefix("X-Receipt: "))
            .unwrap_or_else(|| panic!("{id} carries no receipt: {head}"));
        let crc = u16::from_le_bytes([fit[fit.len() - 2], fit[fit.len() - 1]]);
        let confirm = format!("/api/synced?activity={id}&receipt={receipt}&crc={crc}");
        let (status, body) = sim.phone_request(Method::Post, &confirm, b"");
        assert_eq!(status, 204, "{id}: {body}");
    }
    sim.disconnect_phone();
}

/// The ride numbers `/api/activities` lists, in order.
fn phone_rides(sim: &mut Sim) -> Vec<u32> {
    sim.connect_phone();
    let rides = listed(sim, r#""ride":"#, ',')
        .iter()
        .map(|ride| ride.parse().unwrap())
        .collect();
    sim.disconnect_phone();
    rides
}

/// Each listed ride's field that follows `key`, up to `end`, once both
/// journals are read.
fn listed(sim: &mut Sim, key: &str, end: char) -> Vec<String> {
    for _ in 0..50 {
        let (status, body) = sim.phone_request(Method::Get, "/api/activities", b"");
        assert_eq!(status, 200, "{body}");
        if body.contains(r#""indexing":false"#) {
            return body
                .split(key)
                .skip(1)
                .map(|rest| rest[..rest.find(end).unwrap()].to_string())
                .collect();
        }
        sim.advance(seconds(1));
    }
    panic!("the phone's listing never finished indexing");
}
