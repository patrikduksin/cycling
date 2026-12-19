//! The ROUTES page, opened from Home: the courses the library keeps, the
//! one loaded marked. MOVE walks them, ACT or a tap opens one, and BACK
//! goes Home. A route shows its outline, distance, climb and the way to its
//! start; ACT rides it: it becomes the course loaded and a ride starts at
//! once, as Home's Ride starts one. ROUTES opens from Home only, so a
//! recording ride never changes its course here.
use super::Runtime;
use super::navigation::To;
use crate::compose::builtin::ScreenId;
use crate::compose::input::{ListAct, OnPage};
use crate::compose::registry::ROUTE_MAP;
use crate::screens::routes::{At, Facts, OUTLINE, Outline, Start, screen};
use crate::screens::workout::Page;
use device_api::bulk::ReadWrite;
use device_api::input::Role;
use firmware_services::why;
use vana_domain::kept;
use vana_domain::ride::course::Point;
use vana_draw::chrome::Tone;

/// Where the rider is on the page, and the outline of the route opened.
pub(super) struct RoutesPage {
    at: At,
    focus: usize,
    /// The route the details show, by its library id.
    opened: Option<u32>,
    /// The route ACT asked to ride, until the next service step loads it.
    ride: Option<u32>,
    /// The route `outline` was read from, once it was.
    outlined: Option<u32>,
    outline: [Point; OUTLINE],
    outline_len: usize,
}

impl RoutesPage {
    pub(super) const NEW: Self = Self {
        at: At::List,
        focus: 0,
        opened: None,
        ride: None,
        outlined: None,
        outline: [Point {
            lat_e7: 0,
            lon_e7: 0,
        }; OUTLINE],
        outline_len: 0,
    };

    fn reset(&mut self) {
        self.at = At::List;
        self.focus = 0;
        self.opened = None;
        self.ride = None;
    }
}

impl Runtime {
    pub(super) fn open_routes_page(&mut self) {
        self.routes_page.reset();
        if let Some(active) = self.courses().and_then(|library| {
            let active = library.active()?.id;
            library
                .entries()
                .iter()
                .position(|entry| entry.id == active)
        }) {
            self.routes_page.focus = active;
        }
        self.navigation.go(To::Page(Page::Routes));
        self.display.redraw();
    }

    /// The screen the page shows now.
    pub(super) fn routes_screen(&self) -> ScreenId {
        screen(self.routes_page.at)
    }

    fn kept_count(&self) -> usize {
        self.courses().map_or(0, |library| library.entries().len())
    }

    pub(super) fn routes_list_act(&mut self, act: ListAct) {
        if self.routes_page.at != At::List {
            return why!("routes.unowned", act);
        }
        let count = self.kept_count();
        let page = &mut self.routes_page;
        match act {
            ListAct::Step | ListAct::Enter if count > 0 => page.focus = (page.focus + 1) % count,
            ListAct::Act => self.open_route(self.routes_page.focus),
            ListAct::Tap(row) => self.open_route(usize::from(row)),
            _ => why!("routes.unowned", act),
        }
        self.display.redraw();
    }

    fn open_route(&mut self, at: usize) {
        let Some(id) = self
            .courses()
            .and_then(|library| library.entries().get(at))
            .map(|entry| entry.id)
        else {
            return;
        };
        why!("routes.open", id);
        let page = &mut self.routes_page;
        page.focus = at;
        page.opened = Some(id);
        page.at = At::Route;
    }

    pub(super) fn routes_page_act(&mut self, act: OnPage, now: u64) {
        let busy = self.recorder_busy();
        let page = &mut self.routes_page;
        match (page.at, act) {
            (At::List, OnPage::Back) => {
                page.reset();
                self.navigation.go(To::Home);
            }
            (At::Route, OnPage::Back) => page.at = At::List,
            (At::Route, OnPage::Answer(true)) if busy => {
                self.navigation.toast("NOT WHILE RIDING", Tone::Warn, now);
            }
            (At::Route, OnPage::Answer(true)) => page.ride = page.opened,
            _ => why!("routes.unowned", act),
        }
        self.display.redraw();
    }

    /// Ride the route ACT asked for, and read the outline of the route
    /// opened, at a service step, which has the card.
    pub(super) fn service_routes(&mut self, media: &mut impl ReadWrite, now: u64) {
        if self.navigation.page() != Page::Routes {
            return;
        }
        if let Some(id) = self.routes_page.ride.take() {
            self.ride_route(media, id, now);
            return;
        }
        let page = &self.routes_page;
        let wanted = page.opened.filter(|_| page.at == At::Route);
        if wanted == page.outlined {
            return;
        }
        let files = wanted.and_then(|id| Some(self.courses()?.get(id)?.files));
        let page = &mut self.routes_page;
        page.outline_len =
            match files.map(|files| kept::course::outline(media, files, &mut page.outline)) {
                Some(Ok(Some(len))) => len,
                Some(Err(error)) => {
                    why!("routes.outline_unread", error);
                    0
                }
                _ => 0,
            };
        page.outlined = wanted;
        self.display.redraw();
    }

    /// Load route `id` and start a ride on it, as Home's Ride does.
    fn ride_route(&mut self, media: &mut impl ReadWrite, id: u32, now: u64) {
        if self.recorder_busy() {
            return self.navigation.toast("NOT WHILE RIDING", Tone::Warn, now);
        }
        // The upload builds its course where the loaded one is.
        if self.phone_uploading() {
            return self.navigation.toast("PHONE UPLOADING", Tone::Warn, now);
        }
        let selected = self.select_course(media, Some(id), now);
        why!("routes.ride", id, selected);
        if selected.is_err() {
            return self.navigation.toast("NOT LOADED", Tone::Alert, now);
        }
        self.routes_page.reset();
        self.navigation.go(To::Home);
        self.timing.press(now);
        self.ride_press(Role::Act, false, now, now);
    }

    /// What the page shows this frame: every route kept, or the route
    /// opened with its outline laid into the detail's box.
    pub(super) fn refresh_routes(&mut self) {
        if self.navigation.page() != Page::Routes {
            return;
        }
        let count = self.kept_count();
        let page = &mut self.routes_page;
        page.focus = page.focus.min(count.saturating_sub(1));
        let here = self.readings.live.location_e7;
        let shown = &mut self.routes_shown;
        shown.at = self.routes_page.at;
        shown.focus = self.routes_page.focus;
        shown.rows.clear();
        shown.route = Facts::EMPTY;
        shown.start = Start::Unknown;
        let opened = self.routes_page.opened;
        if let Some(library) = self.track.as_deref().map(|track| track.kept.library()) {
            let active = library.active().map(|entry| entry.id);
            for entry in library.entries() {
                let _ = shown.rows.push(Facts::of(entry, Some(entry.id) == active));
                if Some(entry.id) == opened {
                    shown.route = Facts::of(entry, Some(entry.id) == active);
                    shown.start = Start::of(here, entry.start);
                }
            }
        }
        let page = &self.routes_page;
        let points = match page.outlined == opened && page.at == At::Route {
            true => &page.outline[..page.outline_len],
            false => &[],
        };
        let rect = self
            .composition
            .laids()
            .get(ScreenId::RouteDetail)
            .and_then(|laid| laid.box_of(ROUTE_MAP));
        match rect {
            Some(rect) => shown.outline.lay(points, here, rect),
            None => shown.outline = Outline::EMPTY,
        }
    }
}
