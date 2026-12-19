//! The RIDES page, opened from Home: the rides the journals keep, newest
//! first as the phone lists them. MOVE walks them a screen at a time, ACT
//! or a tap opens one, and BACK goes Home. A ride shows its start, time,
//! distance, climb, power and heart rate; ACT asks DELETE RIDE?, and ACT
//! again hides it here and from the phone (`kept::hidden`), while BACK
//! keeps it. Its records stay in the journal until the journal is cleared.
//! A ride on a volatile journal that the phone has not confirmed cannot be
//! deleted: it is the only copy, and the journal keeps it for the phone.
use super::Runtime;
use super::navigation::To;
use super::phone::rides::Hid;
use crate::clock::Zone;
use crate::compose::input::{ListAct, OnPage};
use crate::screens::rides::{At, Facts, ROWS, Shown, first_of, screen};
use crate::screens::workout::Page;
use firmware_services::why;
use vana_domain::kept::hidden::Key;
use vana_domain::ride::index::Activity;
use vana_domain::ride::medium::Medium;
use vana_draw::chrome::Tone;

/// Where the rider is on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RidesPage {
    at: At,
    /// The focused ride's place in the list.
    focus: usize,
    /// The ride the details show, as it was when it opened.
    opened: Option<Opened>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Opened {
    medium: Medium,
    ride: Activity,
    unsaved: bool,
}

impl RidesPage {
    pub(super) const NEW: Self = Self {
        at: At::List,
        focus: 0,
        opened: None,
    };
}

/// What a ride shows of what its index found.
fn facts(zone: Zone, ride: &Activity, unsaved: bool) -> Facts {
    let narrow = |value: u64| u32::try_from(value).unwrap_or(u32::MAX);
    Facts {
        start: ride.start_utc_ms.map(|ms| zone.local(ms / 1000).0),
        active_s: narrow(ride.active_ms / 1000),
        distance_m: ride.distance_mm.map(|mm| narrow(mm / 1000)),
        ascent_m: ride.ascent_dm.map(|dm| dm / 10),
        avg_power: ride.avg_power,
        normalized_power: ride.normalized_power,
        avg_heart_bpm: ride.avg_heart_bpm,
        unsaved,
    }
}

impl Runtime {
    pub(super) fn open_rides_page(&mut self) {
        self.relist_stale();
        let _ = self.take_hid();
        self.rides_page = RidesPage::NEW;
        self.navigation.go(To::Page(Page::Rides));
        self.display.redraw();
    }

    /// The screen the page shows now.
    pub(super) fn rides_screen(&self) -> crate::compose::builtin::ScreenId {
        let page = &self.rides_page;
        screen(page.at, page.opened.is_some_and(|opened| opened.unsaved))
    }

    fn listed_count(&self) -> usize {
        self.listed_rides().map_or(0, Iterator::count)
    }

    pub(super) fn rides_list_act(&mut self, act: ListAct) {
        if self.rides_page.at != At::List || self.rides_reading() {
            return why!("rides.unowned", act);
        }
        let count = self.listed_count();
        let page = &mut self.rides_page;
        match act {
            ListAct::Step | ListAct::Enter if count > 0 => page.focus = (page.focus + 1) % count,
            ListAct::Act => self.open_ride(self.rides_page.focus),
            ListAct::Tap(row) => {
                let at = first_of(page.focus) + usize::from(row);
                if at < count {
                    page.focus = at;
                    self.open_ride(at);
                }
            }
            _ => why!("rides.unowned", act),
        }
        self.display.redraw();
    }

    fn open_ride(&mut self, at: usize) {
        let Some((medium, ride)) = self.listed_rides().and_then(|mut listed| listed.nth(at)) else {
            return;
        };
        let unsaved = self.sync.protects(medium, ride.ride_id);
        why!("rides.open", ride = ride.ride_id, medium, unsaved);
        self.rides_page.opened = Some(Opened {
            medium,
            ride,
            unsaved,
        });
        self.rides_page.at = At::Ride;
    }

    pub(super) fn rides_page_act(&mut self, act: OnPage, now: u64) {
        let page = &mut self.rides_page;
        let unsaved = page.opened.is_some_and(|opened| opened.unsaved);
        match (page.at, act) {
            (At::List, OnPage::Back) => {
                *page = RidesPage::NEW;
                self.navigation.go(To::Home);
            }
            (At::Ride, OnPage::Back) => page.at = At::List,
            (At::Ride, OnPage::Forget) if !unsaved => page.at = At::Asking,
            (At::Asking, OnPage::Answer(false)) => page.at = At::Ride,
            (At::Asking, OnPage::Answer(true)) => self.delete_ride(now),
            _ => why!("rides.unowned", act),
        }
        self.display.redraw();
    }

    /// Hide the ride shown, at the next service step, which writes the
    /// hidden rides' file before the ride counts as hidden.
    fn delete_ride(&mut self, now: u64) {
        let Some(opened) = self.rides_page.opened else {
            return;
        };
        let refused = if self.recorder_busy() {
            Some("NOT WHILE RIDING")
        } else if self.sync.protects(opened.medium, opened.ride.ride_id) {
            Some("SYNC IT FIRST")
        } else if !self.ask_hide(Key::of(opened.medium, &opened.ride)) {
            Some("NOT DELETED")
        } else {
            None
        };
        why!("rides.delete", ride = opened.ride.ride_id, refused);
        match refused {
            Some(why) => {
                self.navigation.toast(why, Tone::Warn, now);
                self.rides_page.at = At::Ride;
            }
            None => {
                self.rides_page.at = At::List;
                self.rides_page.opened = None;
            }
        }
    }

    /// What the page shows this frame: the rows in view around the focus,
    /// or the ride opened. A hide that failed says so.
    pub(super) fn refresh_rides(&mut self, now: u64) {
        if self.navigation.page() != Page::Rides {
            return;
        }
        if let Some(Hid::Failed(error)) = self.take_hid() {
            why!("rides.not_hidden", error);
            self.navigation.toast("NOT DELETED", Tone::Alert, now);
        }
        let count = self.listed_count();
        let page = &mut self.rides_page;
        page.focus = page.focus.min(count.saturating_sub(1));
        let (focus, at, opened) = (page.focus, page.at, page.opened);
        let zone = self.preferences.options.zone;
        let first = first_of(focus);
        let mut shown = Shown {
            at,
            first,
            focus,
            count,
            reading: self.rides_reading(),
            ..Shown::default()
        };
        if let Some(listed) = self.listed_rides() {
            for (medium, ride) in listed.skip(first).take(ROWS) {
                let unsaved = self.sync.protects(medium, ride.ride_id);
                let _ = shown.rows.push(facts(zone, &ride, unsaved));
            }
        }
        if let Some(opened) = opened {
            shown.ride = facts(zone, &opened.ride, opened.unsaved);
        }
        self.rides_shown = shown;
    }
}
