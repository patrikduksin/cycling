//! PROFILE from Home: the rider steps age, weight and FTP with the buttons,
//! each step saved as the terminal's `PROFILE` saves it, and reads the
//! zones they give.
use super::presentation::Screen;
use super::*;
use crate::app::navigation::To;
use crate::compose::builtin::ScreenId;
use crate::screens::profile::Field;
use crate::screens::workout::Page;
use firmware_shell::preferences::Source;
use std::format;
use vana_domain::ride::zones::{POWER_ZONES, TrainingProfile, lthr_from_age};

struct Bench {
    runtime: Runtime,
    radio: Radio,
    now: u64,
}

impl Bench {
    fn new() -> Self {
        let mut journal = Journal::erased();
        let mut radio = Radio::new();
        let runtime = ready_runtime(&mut journal, &mut radio);
        Self {
            runtime,
            radio,
            now: 1_000,
        }
    }

    fn press(&mut self, role: Role) {
        self.now += 400;
        let now = self.now;
        self.runtime
            .input_received(press(role), now, now, &mut self.radio);
    }

    /// From Home on Ride: MOVE to PROFILE under it, then ACT.
    fn open_from_home(&mut self) {
        self.runtime.navigation.go(To::Page(Page::Home));
        self.runtime.compose_shown();
        assert_eq!(self.runtime.focus_index(), 1, "Home opens on Ride");
        self.press(Role::Move);
        self.press(Role::Act);
        assert_eq!(self.runtime.navigation.page(), Page::Profile);
        assert_eq!(self.runtime.screen_id(), ScreenId::ProfileView);
    }

    fn age(&self) -> Option<u8> {
        self.runtime.preferences.options.rider.age_years()
    }

    fn weight(&self) -> Option<u8> {
        self.runtime.preferences.options.rider.weight_kg()
    }

    fn profile(&self) -> TrainingProfile {
        self.runtime.preferences.profile
    }

    fn editing(&self) -> Option<Field> {
        self.runtime.profile_shown().editing
    }
}

#[test]
fn move_from_ride_reaches_profile_and_back_returns_home() {
    let mut rider = Bench::new();
    rider.open_from_home();
    assert_eq!(rider.runtime.focus_index(), 0, "it opens on AGE");
    rider.press(Role::Back);
    assert_eq!(rider.runtime.navigation.page(), Page::Home);
    rider.runtime.compose_shown();
    assert_eq!(rider.runtime.focus_index(), 1, "back on Ride");
}

#[test]
fn profile_opens_on_age_again_whichever_row_it_closed_on() {
    let mut rider = Bench::new();
    rider.open_from_home();
    for _ in 0..3 {
        rider.press(Role::Move);
    }
    assert_eq!(rider.runtime.focus_index(), 3, "PHONE");
    rider.press(Role::Back);
    rider.open_from_home();
    assert_eq!(rider.runtime.focus_index(), 0, "AGE");
}

#[test]
fn move_walks_the_fields_and_act_edits_each_until_back() {
    let mut rider = Bench::new();
    rider.open_from_home();
    rider.press(Role::Act);
    assert_eq!(rider.editing(), Some(Field::Age));
    assert_eq!(rider.runtime.screen_id(), ScreenId::ProfileEdit);
    rider.press(Role::Act);
    assert_eq!(rider.age(), Some(35), "an unset age starts at 35");
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.press(Role::Move);
    assert_eq!(rider.age(), Some(36));
    rider.press(Role::Back);
    assert_eq!(rider.editing(), None);
    assert_eq!(rider.runtime.navigation.page(), Page::Profile);

    rider.press(Role::Move);
    assert_eq!(rider.runtime.focus_index(), 1, "WEIGHT");
    rider.press(Role::Act);
    assert_eq!(rider.editing(), Some(Field::Weight));
    rider.press(Role::Move);
    rider.press(Role::Move);
    assert_eq!(rider.weight(), Some(74), "an unset weight starts at 75");
    rider.press(Role::Back);

    rider.press(Role::Move);
    rider.press(Role::Act);
    assert_eq!(rider.editing(), Some(Field::Ftp));
    for _ in 0..3 {
        rider.press(Role::Act);
    }
    rider.press(Role::Move);
    assert_eq!(rider.profile().ftp_watts, 225, "215 up three, down one");
    rider.press(Role::Back);
    rider.press(Role::Back);
    assert_eq!(rider.runtime.navigation.page(), Page::Home);
    assert_eq!(rider.age(), Some(36), "leaving keeps every step");
}

#[test]
fn a_value_stops_at_its_range() {
    let mut rider = Bench::new();
    rider.open_from_home();
    rider.press(Role::Move);
    rider.press(Role::Move);
    rider.press(Role::Act);
    for _ in 0..40 {
        rider.press(Role::Move);
    }
    assert_eq!(rider.profile().ftp_watts, 50);
    rider.press(Role::Back);
    rider.press(Role::Move);
    rider.press(Role::Move);
    rider.press(Role::Act);
    assert_eq!(
        rider.editing(),
        Some(Field::Age),
        "MOVE came round past PHONE"
    );
    for _ in 0..70 {
        rider.press(Role::Act);
    }
    assert_eq!(rider.age(), Some(99));
}

#[test]
fn an_age_sets_lthr_from_it_and_the_heart_rates_show() {
    let mut rider = Bench::new();
    rider.runtime.preferences.profile = TrainingProfile::new(215, 175).unwrap();
    rider.open_from_home();
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.press(Role::Move);
    assert_eq!(rider.age(), Some(34));
    assert_eq!(rider.profile().lthr_bpm, lthr_from_age(34));
    let mut heart = vana_draw::text::Text::<24>::new();
    rider.runtime.profile_shown().heart(&mut heart);
    assert_eq!(
        heart.as_str(),
        format!("MAX HR 186  LTHR {}", lthr_from_age(34))
    );
}

#[test]
fn the_zones_follow_the_ftp_the_rider_sets() {
    let mut rider = Bench::new();
    rider.open_from_home();
    let zone = |rider: &Bench, at: usize| {
        let (tag, name, watts) = rider.runtime.profile_shown().zone(at);
        format!("{} {name} {}", tag.as_str(), watts.as_str())
    };
    assert_eq!(zone(&rider, 0), "Z1 RECOVERY 0-118 W");
    assert_eq!(zone(&rider, 6), "Z7 ANAEROBIC 259+ W");
    rider.press(Role::Move);
    rider.press(Role::Move);
    rider.press(Role::Act);
    for _ in 0..13 {
        rider.press(Role::Act);
    }
    assert_eq!(rider.profile().ftp_watts, 280);
    let tops = rider.profile().power_tops();
    for at in 0..POWER_ZONES {
        let (_, _, watts) = rider.runtime.profile_shown().zone(at);
        let low = at.checked_sub(1).map_or(0, |below| tops[below] + 1);
        let want = match tops.get(at) {
            Some(top) => format!("{low}-{top} W"),
            None => format!("{low}+ W"),
        };
        assert_eq!(watts.as_str(), want, "zone {}", at + 1);
    }
}

#[test]
fn the_steps_are_saved_and_a_restart_reads_them() {
    let mut rider = Bench::new();
    let mut screen = Screen::saving();
    rider.open_from_home();
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.press(Role::Back);
    rider.press(Role::Move);
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.press(Role::Back);
    rider.press(Role::Move);
    rider.press(Role::Act);
    rider.press(Role::Act);
    rider.press(Role::Back);
    assert_eq!(
        (rider.age(), rider.weight(), rider.profile().ftp_watts),
        (Some(35), Some(75), 220)
    );
    rider
        .runtime
        .save_preferences(&mut screen.shell, rider.now + 2_000);

    let mut restarted = booted(Profile::HeartRate);
    restarted.load_preferences(&screen.shell.settings, Source::Current);
    let rider_set = restarted.preferences.options.rider;
    assert_eq!(rider_set.age_years(), Some(35));
    assert_eq!(rider_set.weight_kg(), Some(75));
    assert_eq!(
        restarted.preferences.profile,
        TrainingProfile::new(220, lthr_from_age(35)).unwrap()
    );
}
