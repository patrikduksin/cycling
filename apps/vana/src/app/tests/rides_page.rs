//! RIDES from Home: the rides the journal keeps, newest first, one ride's
//! numbers, and DELETE RIDE?, which hides the ride here and from the
//! phone's listing for good while its records stay in the journal; and the
//! phone's own delete, which hides a ride the same way.
use super::phone::{Radio2, Transport, attach, ride_and_save, saved_ride};
use super::*;
use crate::compose::builtin::ScreenId;
use crate::screens::rides::{At, Shown};
use crate::screens::workout::Page;
use device_api::server::{Bond, Method, PhoneLink};
use std::string::String;
use vana_domain::kept::hidden::Key;
use vana_domain::testing::Region;

const BOND: Bond = Bond([0x3c; Bond::BYTES]);
/// The clock a FIT download of an undated ride asks for.
const START: &str = "start=1700000000";

struct Bench {
    runtime: Runtime,
    journal: Journal,
    files: Region,
    sensors: Radio,
    transport: Transport,
    ap: Radio2,
    now: u64,
}

impl Bench {
    /// Two saved rides of about nine seconds on a durable journal, and a
    /// card whose FILES store is formatted.
    fn two_rides() -> Self {
        let mut journal = Journal::erased();
        let (mut runtime, mut sensors, now) = saved_ride(&mut journal);
        let now = ride_and_save(&mut runtime, &mut journal, &mut sensors, now + 1000);
        Self::of(
            runtime,
            journal,
            vana_domain::testing::formatted(),
            sensors,
            now,
        )
    }

    fn of(mut runtime: Runtime, journal: Journal, files: Region, sensors: Radio, now: u64) -> Self {
        attach(&mut runtime);
        runtime.navigation.go(To::Page(Page::Home));
        Self {
            runtime,
            journal,
            files,
            sensors,
            transport: Transport::default(),
            ap: Radio2::default(),
            now,
        }
    }

    /// The device as a power-off leaves it: a new runtime over the same
    /// journal and card.
    fn reboot(self) -> Self {
        let Self {
            mut journal,
            files,
            now,
            ..
        } = self;
        let mut sensors = Radio::new();
        let runtime = ready_runtime(&mut journal, &mut sensors);
        Self::of(runtime, journal, files, sensors, now)
    }

    fn serve(&mut self) {
        self.now += 20;
        self.runtime.serve_phone(
            &mut self.transport,
            &mut self.ap,
            &mut self.journal,
            &mut self.files,
            self.now,
        );
    }

    fn press(&mut self, role: Role) {
        self.now += 400;
        let now = self.now;
        self.runtime
            .input_received(press(role), now, now, &mut self.sensors);
        self.serve();
    }

    /// From Home on Ride: MOVE past PROFILE to RIDES, then ACT, and serve
    /// until the list is read.
    fn open_from_home(&mut self) {
        self.runtime.navigation.go(To::Page(Page::Home));
        self.runtime.compose_shown();
        assert_eq!(self.runtime.focus_index(), 1, "Home opens on Ride");
        self.press(Role::Move);
        self.press(Role::Move);
        self.press(Role::Act);
        assert_eq!(self.runtime.navigation.page(), Page::Rides);
        assert_eq!(self.runtime.screen_id(), ScreenId::RidesList);
        for _ in 0..50 {
            if !self.runtime.rides_reading() {
                break;
            }
            self.serve();
        }
        assert!(!self.runtime.rides_reading(), "the list is read");
    }

    fn toast(&mut self) -> Option<String> {
        let toast = self.runtime.toast(self.now)?;
        Some(String::from_utf8(toast.text().to_vec()).unwrap())
    }

    fn shown(&mut self) -> Shown {
        self.runtime.refresh_rides(self.now);
        self.runtime.rides_shown.clone()
    }

    /// The ride ids `/api/activities` lists to the paired phone, in order.
    fn phone_lists(&mut self) -> Vec<u32> {
        self.runtime.hold_bond(Some(BOND));
        self.transport.link = PhoneLink::Connected;
        for _ in 0..50 {
            let body = self.get("/api/activities");
            if body.contains(r#""indexing":false"#) {
                return body
                    .split(r#""ride":"#)
                    .skip(1)
                    .map(|rest| rest[..rest.find(',').unwrap()].parse().unwrap())
                    .collect();
            }
        }
        panic!("indexing never ended");
    }

    fn get(&mut self, path: &str) -> String {
        self.get_with(path, "")
    }

    fn get_with(&mut self, path: &str, query: &str) -> String {
        self.transport.ask(Method::Get, path, query, "");
        self.response(path)
    }

    fn delete(&mut self, path: &str) -> String {
        self.transport.ask(Method::Delete, path, "", "");
        self.response(path)
    }

    /// The whole response to the request the transport holds.
    fn response(&mut self, path: &str) -> String {
        let mut response = Vec::new();
        for _ in 0..2000 {
            self.serve();
            response.append(&mut self.transport.pending);
            if self.transport.finished {
                return String::from_utf8_lossy(&response).into_owned();
            }
        }
        panic!("{path} never finished");
    }
}

#[test]
fn the_list_shows_both_rides_newest_first_and_back_returns_home() {
    let mut rider = Bench::two_rides();
    rider.open_from_home();
    let shown = rider.shown();
    assert_eq!((shown.count, shown.focus, shown.rows.len()), (2, 0, 2));
    assert!(shown.note().is_none());
    let started = |shown: &Shown, row: usize| shown.rows[row].active_s;
    assert!(
        started(&shown, 0) >= 8 && started(&shown, 1) >= 8,
        "{shown:?}"
    );
    rider.press(Role::Move);
    assert_eq!(rider.shown().focus, 1);
    rider.press(Role::Move);
    assert_eq!(rider.shown().focus, 0, "MOVE wraps to the newest");
    rider.press(Role::Back);
    assert_eq!(rider.runtime.navigation.page(), Page::Home);
    assert_eq!(
        rider.phone_lists(),
        [2, 1],
        "the phone lists them newest first too"
    );
}

#[test]
fn act_opens_a_ride_with_its_numbers_and_back_returns_to_the_list() {
    let mut rider = Bench::two_rides();
    rider.open_from_home();
    rider.press(Role::Move);
    rider.press(Role::Act);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RideDetail);
    let shown = rider.shown();
    assert_eq!(shown.at, At::Ride);
    let ride = shown.ride;
    assert!((8..=10).contains(&ride.active_s), "{ride:?}");
    assert_eq!(ride.avg_heart_bpm, Some(72), "the strap read 72");
    assert_eq!(ride.avg_power, None);
    assert_eq!(ride.ascent_m, None);
    assert!(!ride.unsaved);
    rider.press(Role::Back);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RidesList);
    assert_eq!(rider.shown().focus, 1, "the list keeps its focus");
}

#[test]
fn delete_asks_first_and_back_keeps_the_ride() {
    let mut rider = Bench::two_rides();
    rider.open_from_home();
    rider.press(Role::Act);
    rider.press(Role::Act);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RideDelete);
    rider.press(Role::Back);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RideDetail);
    rider.press(Role::Back);
    assert_eq!(rider.shown().count, 2, "nothing was hidden");
    assert_eq!(rider.phone_lists(), [2, 1]);
}

#[test]
fn a_deleted_ride_leaves_the_list_and_the_phone_and_stays_hidden_after_a_reboot() {
    let mut rider = Bench::two_rides();
    rider.phone_lists();
    let listing = rider.get("/api/activities");
    let id = listing.split(r#""id":""#).nth(1).unwrap();
    let fit = std::format!("/api/activities/{}.fit", &id[..id.find('"').unwrap()]);
    let found = rider.get_with(&fit, START);
    assert!(found.starts_with("HTTP/1.1 200"), "{fit}: {}", &found[..80]);
    rider.open_from_home();
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.press(Role::Act);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RidesList);
    rider.serve();
    let shown = rider.shown();
    assert_eq!(shown.count, 1, "the newest ride is gone");
    assert_eq!(rider.toast(), None, "it was saved");
    assert_eq!(rider.phone_lists(), [1]);
    let response = rider.get_with(&fit, START);
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");

    let mut rebooted = rider.reboot();
    rebooted.open_from_home();
    assert_eq!(rebooted.shown().count, 1, "still hidden after a power-off");
    assert_eq!(rebooted.phone_lists(), [1]);
    assert_eq!(
        hidden_ids(&mut rebooted.journal),
        [2],
        "kept by ride, not by place"
    );
    assert_eq!(
        vana_domain::kept::hidden::load(&mut rebooted.files).map(|keys| keys.len()),
        Ok(0),
        "an internal ride is kept beside its records, not on the card"
    );
}

/// The ride ids the internal flash keeps hidden.
fn hidden_ids(journal: &mut Journal) -> Vec<u32> {
    vana_domain::kept::hidden::internal::load(&mut journal.2)
        .1
        .unwrap()
        .iter()
        .map(|key| key.ride_id)
        .collect()
}

#[test]
fn without_rides_the_list_says_so() {
    let mut journal = Journal::erased();
    let mut sensors = Radio::new();
    let runtime = ready_runtime(&mut journal, &mut sensors);
    let mut rider = Bench::of(
        runtime,
        journal,
        vana_domain::testing::formatted(),
        sensors,
        1_000,
    );
    rider.open_from_home();
    let shown = rider.shown();
    assert_eq!(shown.count, 0);
    assert_eq!(shown.note(), Some("No rides yet"));
    rider.press(Role::Act);
    assert_eq!(
        rider.runtime.screen_id(),
        ScreenId::RidesList,
        "nothing opens"
    );
}

#[test]
fn a_ride_the_phone_has_not_confirmed_cannot_be_deleted() {
    let mut journal = Journal::volatile(SECTORS);
    let (runtime, sensors, now) = saved_ride(&mut journal);
    let mut rider = Bench::of(
        runtime,
        journal,
        vana_domain::testing::formatted(),
        sensors,
        now,
    );
    rider.open_from_home();
    rider.press(Role::Act);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RideUnsaved);
    assert!(rider.shown().ride.unsaved);
    rider.press(Role::Act);
    assert_eq!(
        rider.runtime.screen_id(),
        ScreenId::RideUnsaved,
        "no DELETE"
    );
    rider.press(Role::Back);
    assert_eq!(rider.shown().count, 1);
}

#[test]
fn a_tap_on_a_row_opens_its_ride() {
    let mut rider = Bench::two_rides();
    rider.open_from_home();
    rider.runtime.carry(
        crate::compose::input::Action::List(crate::compose::input::ListAct::Tap(1)),
        false,
        (rider.now, rider.now),
        &mut rider.sensors,
    );
    assert_eq!(rider.runtime.screen_id(), ScreenId::RideDetail);
    assert_eq!(rider.shown().focus, 1);
}

/// The newest ride deleted from RIDES: ACT opens it, ACT asks, ACT confirms.
fn delete_newest(rider: &mut Bench) {
    rider.open_from_home();
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.serve();
}

#[test]
fn without_a_card_a_deleted_ride_stays_hidden_after_a_reboot() {
    let mut rider = Bench::two_rides();
    rider.files = Region::default();
    delete_newest(&mut rider);
    assert_eq!(rider.shown().count, 1, "the newest ride is gone");
    assert_eq!(rider.toast(), None, "it was saved");
    assert_eq!(rider.phone_lists(), [1]);
    assert_eq!(hidden_ids(&mut rider.journal), [2]);

    let mut rebooted = rider.reboot();
    rebooted.open_from_home();
    assert_eq!(rebooted.shown().count, 1, "still hidden after a power-off");
    assert_eq!(rebooted.phone_lists(), [1]);
    assert!(
        vana_domain::kept::hidden::load(&mut rebooted.files).is_err(),
        "the card is still blank"
    );
}

#[test]
fn a_journal_clear_forgets_the_rides_it_hid() {
    let mut rider = Bench::two_rides();
    rider.files = Region::default();
    delete_newest(&mut rider);
    assert_eq!(hidden_ids(&mut rider.journal), [2]);
    let _ = vana_domain::ride::settle::reset(
        vana_domain::ride::medium::Medium::Internal,
        &mut rider.files,
        &mut rider.journal.2,
    );
    assert_eq!(
        hidden_ids(&mut rider.journal),
        [0; 0],
        "even without a card"
    );
}

#[test]
fn a_region_another_build_wrote_is_kept_and_the_ride_is_not_deleted() {
    let mut rider = Bench::two_rides();
    firmware_services::storage::Journal::new(
        &mut rider.journal.2,
        device_api::storage::Region::Hidden,
    )
    .save(b"VHID\x02")
    .unwrap();
    let before = rider.journal.2.bytes.clone();
    delete_newest(&mut rider);
    assert_eq!(rider.shown().count, 2, "the ride is back in the list");
    assert_eq!(rider.toast().as_deref(), Some("NOT DELETED"));
    assert_eq!(rider.phone_lists(), [2, 1]);
    assert_eq!(rider.journal.2.bytes, before, "never written over");
}

/// The `id` of each ride `/api/activities` lists, in order.
fn listed_ids(rider: &mut Bench) -> Vec<String> {
    rider.phone_lists();
    rider
        .get("/api/activities")
        .split(r#""id":""#)
        .skip(1)
        .map(|rest| String::from(&rest[..rest.find('"').unwrap()]))
        .collect()
}

#[test]
fn each_listed_ride_carries_its_averages_and_climb() {
    let mut rider = Bench::two_rides();
    rider.phone_lists();
    let listing = rider.get("/api/activities");
    let rides = listing.matches(
        r#""heart":true,"avg_power":null,"np":null,"avg_hr":72,"ascent_m":null,"end":"saved","#,
    );
    assert_eq!(rides.count(), 2, "{listing}");
}

#[test]
fn the_phone_deletes_a_ride_which_leaves_its_listing_and_the_page() {
    let mut rider = Bench::two_rides();
    let ids = listed_ids(&mut rider);
    let path = std::format!("/api/activities/{}", ids[0]);
    let response = rider.delete(&path);
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let hidden = std::format!(r#"{{"hidden":"{}"}}"#, ids[0]);
    assert!(response.ends_with(&hidden), "{response}");
    rider.serve();
    assert_eq!(
        hidden_ids(&mut rider.journal),
        [2],
        "written at the next service step"
    );
    assert_eq!(rider.phone_lists(), [1]);
    let fit = rider.get_with(&std::format!("{path}.fit"), START);
    assert!(fit.starts_with("HTTP/1.1 404"), "{fit}");
    let again = rider.delete(&path);
    assert!(again.starts_with("HTTP/1.1 404"), "{again}");
    rider.open_from_home();
    assert_eq!(rider.shown().count, 1, "gone from RIDES too");
}

#[test]
fn the_phone_cannot_delete_a_ride_the_device_does_not_keep() {
    let mut rider = Bench::two_rides();
    rider.phone_lists();
    for path in [
        "/api/activities/i999-7",
        "/api/activities/i0-9",
        "/api/activities/nope",
    ] {
        let response = rider.delete(path);
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert!(response.ends_with(r#"{"error":"activity"}"#), "{response}");
    }
    assert_eq!(rider.phone_lists(), [2, 1]);
}

#[test]
fn a_phone_delete_while_another_hide_waits_is_refused() {
    let mut rider = Bench::two_rides();
    rider.phone_lists();
    let listed: Vec<_> = rider.runtime.listed_rides().unwrap().collect();
    let (medium, newest) = listed[0];
    let (older_medium, older) = listed[1];
    assert!(rider.runtime.ask_hide(Key::of(older_medium, &older)));
    // A service step writes a waiting hide before it routes the next
    // request, so the route is called between the two.
    rider
        .transport
        .ask(Method::Delete, "/api/activities/newest", "", "");
    let id = rider.transport.request.as_ref().unwrap().id;
    rider
        .runtime
        .hide_ride(id, (medium, newest.start_slot, newest.ride_id));
    let response = rider.response("DELETE");
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(response.ends_with(r#"{"error":"busy"}"#), "{response}");
    assert_eq!(
        rider.phone_lists(),
        [2],
        "the waiting hide is written, the refused one is not"
    );
}

#[test]
fn the_phone_cannot_delete_a_ride_it_has_not_confirmed() {
    let mut journal = Journal::volatile(SECTORS);
    let (runtime, sensors, now) = saved_ride(&mut journal);
    let mut rider = Bench::of(
        runtime,
        journal,
        vana_domain::testing::formatted(),
        sensors,
        now,
    );
    let ids = listed_ids(&mut rider);
    let response = rider.delete(&std::format!("/api/activities/{}", ids[0]));
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(response.ends_with(r#"{"error":"unsaved"}"#), "{response}");
    assert_eq!(rider.phone_lists(), [1]);
}
