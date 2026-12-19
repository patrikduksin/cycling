//! ROUTES from Home: the courses the library keeps, one route's facts and
//! outline, and RIDE, which loads it and starts a ride; and ROUTE COMPLETE,
//! the short note at a course's end.
use super::phone::{Upload, loop_gpx};
use super::*;
use crate::app::course::{RouteNote, complete_note};
use crate::compose::builtin::ScreenId;
use crate::screens::routes::{At, Shown, Start};
use crate::screens::workout::Page;
use device_api::server::Method;
use vana_draw::chrome::{Toast, Tone};

impl Upload {
    /// Keep `name` in the library as the phone adds it, from `source`.
    fn add(&mut self, name: &str, points: usize, source: &str) {
        let gpx = loop_gpx(name, points);
        let query = std::format!("source={source}");
        let (status, body) = self.request(Method::Put, "/api/courses", &query, gpx.as_bytes(), 512);
        assert_eq!(status, 201, "{body}");
    }

    /// A tick over the journal and the card, as the device runs one.
    fn tick(&mut self) {
        self.now += 100;
        self.runtime.tick(
            &mut self.journal,
            &mut self.files,
            self.now,
            &mut self.sensors,
            &mut Absent,
            Observations {
                position: &Absent,
                network_time: Default::default(),
                input: &Absent,
                physical: no_physical_sensors(),
                fitted: FITTED,
            },
        );
    }

    fn press(&mut self, role: Role) {
        self.now += 400;
        let now = self.now;
        self.runtime
            .input_received(press(role), now, now, &mut self.sensors);
        self.tick();
    }

    /// From Home on Ride: MOVE past PROFILE and RIDES to ROUTES, then ACT.
    fn open_routes(&mut self) {
        self.runtime.navigation.go(To::Page(Page::Home));
        self.runtime.compose_shown();
        assert_eq!(self.runtime.focus_index(), 1, "Home opens on Ride");
        for _ in 0..3 {
            self.press(Role::Move);
        }
        self.press(Role::Act);
        assert_eq!(self.runtime.navigation.page(), Page::Routes);
        assert_eq!(self.runtime.screen_id(), ScreenId::RoutesList);
    }

    /// What the page shows, laid as a frame lays it.
    fn shown(&mut self) -> Shown {
        self.runtime.compose_shown();
        self.runtime.refresh_routes();
        self.runtime.routes_shown.clone()
    }

    fn active(&self) -> Option<u32> {
        Some(self.runtime.courses()?.active()?.id)
    }
}

#[test]
fn the_list_shows_the_kept_routes_and_opens_on_the_one_loaded() {
    let mut rider = Upload::new();
    rider.add("Lakeside", 40, "gpx");
    rider.add("Cerro", 50, "strava-route");
    let page = loop_gpx("River road", 60);
    assert_eq!(rider.send(Method::Put, page.as_bytes(), 512).0, 200);
    rider.open_routes();
    let shown = rider.shown();
    let names: Vec<_> = shown.rows.iter().map(|row| row.name()).collect();
    assert_eq!(names, ["LAKESIDE", "CERRO", "RIVER ROAD"]);
    let tags: Vec<_> = shown.rows.iter().map(|row| row.tag.words()).collect();
    assert_eq!(tags, ["GPX", "STRAVA", "GPX"]);
    let active: Vec<_> = shown.rows.iter().map(|row| row.active).collect();
    assert_eq!(active, [false, false, true]);
    assert_eq!(shown.focus, 2, "it opens on the one loaded");
    let mut count = vana_draw::text::Text::<8>::new();
    shown.count(&mut count);
    assert_eq!(count.as_str(), "3/5");

    rider.press(Role::Move);
    assert_eq!(rider.shown().focus, 0, "MOVE wraps to the first");
    rider.press(Role::Back);
    assert_eq!(rider.runtime.navigation.page(), Page::Home);
}

#[test]
fn act_opens_a_route_with_its_facts_and_outline_and_back_returns_to_the_list() {
    let mut rider = Upload::new();
    rider.add("Lakeside", 40, "gpx");
    rider.add("Cerro", 50, "strava-segment");
    rider.open_routes();
    rider.press(Role::Move);
    rider.press(Role::Act);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RouteDetail);
    rider.tick();
    let shown = rider.shown();
    assert_eq!(shown.at, At::Route);
    assert_eq!(shown.route.name(), "CERRO");
    assert_eq!(shown.route.tag.words(), "SEG");
    assert!(shown.route.distance_m > 1_000, "{:?}", shown.route);
    assert_eq!(shown.start, Start::Unknown, "no fix yet");
    assert!(!shown.outline.is_empty(), "read from the card");
    assert_eq!(rider.active(), None, "opening loads nothing");

    rider.press(Role::Back);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RoutesList);
    assert_eq!(rider.shown().focus, 1, "the list keeps its focus");
}

#[test]
fn ride_loads_the_route_and_starts_a_ride_on_main() {
    let mut rider = Upload::new();
    rider.add("Lakeside", 40, "gpx");
    rider.add("Cerro", 50, "gpx");
    rider.open_routes();
    rider.press(Role::Move);
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.tick();
    assert_eq!(rider.active(), Some(2), "the route opened is the course");
    assert_eq!(rider.points().len(), 50, "and it is in memory");
    assert_eq!(rider.runtime.navigation.page(), Page::Ride);
    assert_eq!(rider.runtime.screen_id(), ScreenId::RideMain);
    assert!(rider.runtime.recorder_busy(), "a ride records");
}

/// The upload builds its course where the loaded one is: neither ROUTES
/// nor the console's `COURSE SELECT` loads another meanwhile.
#[test]
fn no_route_loads_while_the_phone_uploads_one() {
    let mut rider = Upload::new();
    rider.add("Lakeside", 40, "gpx");
    rider.add("Cerro", 50, "gpx");
    let active = rider.active();
    let third = loop_gpx("Third", 300);
    rider.begin(Method::Put, "/api/courses", "", third.as_bytes(), 64);
    for _ in 0..3 {
        rider.step();
    }
    assert!(rider.runtime.phone_uploading());

    rider.open_routes();
    rider.press(Role::Move);
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.tick();
    let toast = rider.runtime.toast(rider.now).expect("a toast");
    assert_eq!(toast.text(), b"PHONE UPLOADING");
    assert_eq!(rider.active(), active, "the loaded course stays");
    assert_eq!(rider.runtime.navigation.page(), Page::Routes);
    assert!(!rider.runtime.recorder_busy(), "no ride starts");

    let mut out = std::string::String::new();
    let now = rider.now;
    let reply = rider.runtime.command(
        "COURSE SELECT 1",
        &mut rider.journal,
        &mut rider.files,
        now,
        &mut out,
    );
    assert_eq!(reply, "BUSY");
    assert_eq!(rider.active(), active);

    let (status, body) = rider.answer();
    assert_eq!(status, 201, "{body}");
    assert!(body.contains(r#""name":"THIRD""#), "{body}");
    assert!(!rider.runtime.phone_uploading());
    rider.now += 5_000;
    rider.press(Role::Act);
    rider.tick();
    assert_eq!(rider.active(), Some(2), "once it is kept, the route rides");
    assert_eq!(rider.points().len(), 50);
}

#[test]
fn without_routes_the_list_says_so_and_nothing_opens() {
    let mut rider = Upload::new();
    rider.open_routes();
    let shown = rider.shown();
    assert!(shown.rows.is_empty());
    rider.press(Role::Act);
    assert_eq!(
        rider.runtime.screen_id(),
        ScreenId::RoutesList,
        "nothing opens"
    );
    rider.press(Role::Move);
    assert_eq!(rider.shown().focus, 0);
}

#[test]
fn route_complete_names_the_distance_and_time_under_its_words_for_5_s() {
    let note = RouteNote {
        at: 10_000,
        distance_m: Some(42_149),
        secs: 5_530,
    };
    let said = |note: &RouteNote, now| {
        complete_note(note, now).map(|text| std::string::String::from(text.as_str()))
    };
    assert_eq!(said(&note, 9_999), None, "not before the end");
    assert_eq!(said(&note, 10_000).as_deref(), Some("42.1 KM · 1:32:10"));
    assert_eq!(
        said(&note, 14_999).as_deref(),
        Some("42.1 KM · 1:32:10"),
        "h:mm:ss over an hour, for the whole 5 s"
    );
    assert_eq!(said(&note, 15_000), None, "gone after 5 s");
    for (distance_m, secs, line, what) in [
        (Some(5_270), 724, "5.3 KM · 12:04", "m:ss under an hour"),
        (Some(750), 42, "0.8 KM · 0:42", "under a minute"),
        (Some(800), 3_600, "0.8 KM · 1:00:00", "an hour exactly"),
        (None, 724, "12:04", "the time alone without a known length"),
        (
            Some(999_949),
            359_999,
            "999.9 KM · 99:59:59",
            "the widest fits",
        ),
    ] {
        let note = RouteNote {
            distance_m,
            secs,
            ..note
        };
        assert_eq!(said(&note, 12_000).as_deref(), Some(line), "{what}");
    }
}

#[test]
fn route_complete_is_one_toast_with_its_words_over_the_distance_and_time() {
    let toast = Toast::with_detail("ROUTE COMPLETE", "5.3 KM · 12:04", Tone::Good);
    assert_eq!(toast.text(), b"ROUTE COMPLETE");
    assert_eq!(toast.detail(), Some("5.3 KM · 12:04".as_bytes()));
}
