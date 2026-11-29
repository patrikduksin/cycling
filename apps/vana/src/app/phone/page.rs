//! The Phone page, which the sheet's Phone row opens, and the pairing
//! takeover. Unpaired, or after Pair new, the page opens the pairing window
//! and tells the rider to open VANA on the iPhone close by; BACK, the
//! timeout and leaving the page close it. Paired, it shows the paired page
//! with Forget and Pair new.
//!
//! Whenever a phone pairs, from any screen, its six digits take over the
//! display while the device confirms them, then a tick once the bond is
//! made; the screen the rider was on comes back after it. A bond made from
//! the page's window closes the page.
use super::Runtime;
use crate::app::navigation::To;
use crate::compose::input::OnPage;
use crate::screens::phone::Shown;
use crate::screens::sheet::PhoneRow;
use crate::screens::workout::Page;
use device_api::server::PhoneLink;
use firmware_services::why;

pub const WINDOW_MS: u64 = 2 * 60 * 1000;
pub const TICK_MS: u64 = 3_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// The pairing window is open for a new phone.
    Window {
        until: u64,
    },
    Paired,
    Forget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Stay,
    Close,
    Forget,
}

#[derive(Default)]
pub(super) struct Flow {
    state: Option<State>,
}

impl Flow {
    /// The page holds the pairing window open for a new phone.
    pub(super) fn pairing_new(&self) -> bool {
        matches!(self.state, Some(State::Window { .. }))
    }

    fn open(&mut self, paired: bool, now: u64) -> Step {
        self.state = Some(if paired {
            State::Paired
        } else {
            State::Window {
                until: now.saturating_add(WINDOW_MS),
            }
        });
        Step::Stay
    }

    fn close(&mut self) -> Step {
        self.state = None;
        Step::Close
    }

    fn act(&mut self, act: OnPage, now: u64) -> Step {
        match (self.state, act) {
            (Some(State::Paired), OnPage::Forget) => {
                self.state = Some(State::Forget);
                Step::Stay
            }
            (Some(State::Paired), OnPage::Pair) => self.open(false, now),
            (Some(State::Forget), OnPage::Answer(true)) => {
                self.state = None;
                Step::Forget
            }
            (Some(State::Forget), _) => {
                self.state = Some(State::Paired);
                Step::Stay
            }
            (_, OnPage::Back) => self.close(),
            _ => Step::Stay,
        }
    }

    /// The flow lives only while its page is in front: any other page closes
    /// it, as BACK does. The window outlasts its timeout while a phone is
    /// confirming its digits.
    fn tick(&mut self, now: u64, in_front: bool, confirming: bool) -> Step {
        match self.state {
            Some(_) if !in_front => self.close(),
            Some(State::Window { until }) if now >= until && !confirming => self.close(),
            _ => Step::Stay,
        }
    }

    /// A phone bonded: the window it was open for has done its work.
    fn bonded(&mut self) -> Step {
        if self.pairing_new() {
            return self.close();
        }
        Step::Stay
    }

    fn shown(&self, connected: bool) -> Option<Shown> {
        Some(match self.state? {
            State::Window { .. } => Shown::Window,
            State::Paired => Shown::Paired { connected },
            State::Forget => Shown::Forget,
        })
    }
}

/// What takes over the display while a phone pairs, from any screen. It
/// follows the link alone: the digits while the device confirms them, the
/// tick once that link comes up bonded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Takeover {
    #[default]
    Off,
    Digits(u32),
    Tick {
        until: u64,
    },
}

impl Takeover {
    /// Follow this pass's link; true once a phone that confirmed its digits
    /// holds the link.
    fn linked(&mut self, link: PhoneLink, now: u64) -> bool {
        let (next, bonded) = match (*self, link) {
            (_, PhoneLink::Confirming { digits }) => (Self::Digits(digits), false),
            (Self::Digits(_), PhoneLink::Connected) => (
                Self::Tick {
                    until: now.saturating_add(TICK_MS),
                },
                true,
            ),
            (Self::Digits(_), _) => (Self::Off, false),
            (Self::Tick { until }, _) if now >= until => (Self::Off, false),
            (held, _) => (held, false),
        };
        *self = next;
        bonded
    }

    /// Any key closes the tick; the digits stay until the pairing ends.
    fn dismiss(&mut self) -> bool {
        let tick = matches!(self, Self::Tick { .. });
        if tick {
            *self = Self::Off;
        }
        tick
    }

    fn shown(self) -> Option<Shown> {
        match self {
            Self::Off => None,
            Self::Digits(digits) => Some(Shown::Digits(digits)),
            Self::Tick { .. } => Some(Shown::Done),
        }
    }
}

impl Runtime {
    pub(in crate::app) fn open_phone_page(&mut self, now: u64) {
        if self.ride.recording() {
            why!("phone.page_while_riding");
            return;
        }
        let paired = self.phone.pairing.standing().is_some();
        let step = self.phone_flow(|flow| flow.open(paired, now));
        self.navigation.go(To::Page(Page::Phone));
        self.phone_step(step);
    }

    pub(in crate::app) fn phone_page_act(&mut self, act: OnPage, now: u64) {
        let step = self.phone_flow(|flow| flow.act(act, now));
        self.phone_step(step);
    }

    pub(in crate::app) fn tick_phone_page(&mut self, now: u64) {
        let step = if self.ride.recording() && self.phone.page.state.is_some() {
            self.phone_flow(Flow::close)
        } else {
            let in_front = self.navigation.page() == Page::Phone;
            let confirming = matches!(self.phone.takeover, Takeover::Digits(_));
            self.phone_flow(|flow| flow.tick(now, in_front, confirming))
        };
        self.phone_step(step);
    }

    /// Follow the pass's link into the takeover.
    pub(super) fn phone_page_linked(&mut self, link: PhoneLink, now: u64) {
        let before = self.phone.takeover;
        let bonded = self.phone.takeover.linked(link, now);
        if before == self.phone.takeover {
            return;
        }
        if before == Takeover::Off {
            self.close_sheet();
        }
        if bonded {
            why!("phone.paired");
            log::info!(target: "phone", "VANA_PHONE paired");
            let step = self.phone_flow(Flow::bonded);
            self.phone_step(step);
        }
        self.display.redraw();
    }

    /// The phone forgot the bond over its link: clear it, and close the
    /// page's paired view it leaves stale.
    pub(super) fn phone_forgot(&mut self) {
        why!("phone.forgotten_by_phone");
        self.phone.pairing.forget();
        if matches!(self.phone.page.state, Some(State::Paired | State::Forget)) {
            let step = self.phone_flow(Flow::close);
            self.phone_step(step);
        }
    }

    /// What pairing shows over every screen, if anything.
    pub(in crate::app) fn pairing_takeover(&self) -> Option<Shown> {
        self.phone.takeover.shown()
    }

    /// A key while the takeover shows: the tick closes.
    pub(in crate::app) fn pairing_key(&mut self) {
        if self.phone.takeover.dismiss() {
            self.display.redraw();
        }
    }

    pub(in crate::app) fn phone_row(&self) -> PhoneRow {
        match self.phone.pairing.standing() {
            None => PhoneRow::NotPaired,
            Some(_) if self.phone_connected() => PhoneRow::Connected,
            Some(_) => PhoneRow::Paired,
        }
    }

    fn phone_connected(&self) -> bool {
        self.phone.link == PhoneLink::Connected
    }

    /// What the Phone page shows: the takeover over it, else its own state.
    pub(in crate::app) fn phone_shown(&self) -> Option<Shown> {
        self.pairing_takeover()
            .or_else(|| self.phone.page.shown(self.phone_connected()))
    }

    fn phone_flow(&mut self, step: impl FnOnce(&mut Flow) -> Step) -> Step {
        let step = step(&mut self.phone.page);
        if step == Step::Forget {
            self.phone.pairing.forget();
        }
        step
    }

    fn phone_step(&mut self, step: Step) {
        match step {
            Step::Stay => return,
            Step::Close | Step::Forget => {
                if self.navigation.page() == Page::Phone {
                    self.navigation.go(To::Home);
                }
            }
        }
        self.display.redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Flow {
        let mut flow = Flow::default();
        assert_eq!(flow.open(false, 0), Step::Stay);
        flow
    }

    #[test]
    fn unpaired_it_opens_the_pairing_window() {
        let flow = window();
        assert!(flow.pairing_new());
        assert_eq!(flow.shown(false), Some(Shown::Window));
    }

    #[test]
    fn back_the_timeout_and_another_page_close_the_window() {
        let mut flow = window();
        assert_eq!(flow.act(OnPage::Back, 1), Step::Close);
        assert!(!flow.pairing_new());
        let mut flow = window();
        assert_eq!(flow.tick(WINDOW_MS - 1, true, false), Step::Stay);
        assert_eq!(flow.tick(WINDOW_MS, true, false), Step::Close);
        assert_eq!(flow.shown(false), None);
        let mut flow = window();
        assert_eq!(flow.tick(1, false, false), Step::Close);
        assert!(!flow.pairing_new());
    }

    #[test]
    fn the_window_outlasts_its_timeout_while_a_phone_confirms() {
        let mut flow = window();
        assert_eq!(flow.tick(WINDOW_MS, true, true), Step::Stay);
        assert!(flow.pairing_new());
        assert_eq!(flow.bonded(), Step::Close, "the bond closes it");
        assert!(!flow.pairing_new());
    }

    #[test]
    fn paired_it_opens_on_the_paired_page_with_forget_and_pair_new() {
        let mut flow = Flow::default();
        assert_eq!(flow.open(true, 0), Step::Stay);
        assert_eq!(flow.shown(true), Some(Shown::Paired { connected: true }));
        assert!(!flow.pairing_new(), "the bond stands, the window is shut");
        assert_eq!(flow.act(OnPage::Forget, 1), Step::Stay);
        assert_eq!(flow.shown(false), Some(Shown::Forget));
        assert_eq!(flow.act(OnPage::Back, 2), Step::Stay, "back to the page");
        assert_eq!(flow.shown(false), Some(Shown::Paired { connected: false }));
        flow.act(OnPage::Forget, 3);
        assert_eq!(flow.act(OnPage::Answer(true), 4), Step::Forget);
        assert_eq!(flow.shown(false), None);

        let mut flow = Flow::default();
        flow.open(true, 0);
        assert_eq!(flow.bonded(), Step::Stay, "no window, nothing to close");
        assert_eq!(flow.act(OnPage::Pair, 5), Step::Stay);
        assert!(flow.pairing_new(), "Pair new opens the window");
        assert_eq!(flow.shown(false), Some(Shown::Window));
        assert_eq!(flow.act(OnPage::Back, 6), Step::Close);
    }

    #[test]
    fn the_takeover_shows_the_digits_then_the_tick_once_the_link_comes_up() {
        let mut takeover = Takeover::default();
        assert!(!takeover.linked(PhoneLink::Advertising, 0));
        assert_eq!(takeover.shown(), None);
        let confirming = PhoneLink::Confirming { digits: 42_917 };
        assert!(!takeover.linked(confirming, 1));
        assert_eq!(takeover.shown(), Some(Shown::Digits(42_917)));
        assert!(!takeover.dismiss(), "keys leave the digits up");
        assert!(takeover.linked(PhoneLink::Connected, 10));
        assert_eq!(takeover.shown(), Some(Shown::Done));
        assert!(!takeover.linked(PhoneLink::Connected, 10 + TICK_MS - 1));
        assert_eq!(takeover.shown(), Some(Shown::Done));
        takeover.linked(PhoneLink::Connected, 10 + TICK_MS);
        assert_eq!(takeover.shown(), None);
    }

    #[test]
    fn a_pairing_that_fails_drops_the_digits_and_a_key_closes_the_tick() {
        let mut takeover = Takeover::default();
        takeover.linked(PhoneLink::Confirming { digits: 1 }, 0);
        assert!(!takeover.linked(PhoneLink::Advertising, 1));
        assert_eq!(takeover.shown(), None);
        assert!(
            !takeover.linked(PhoneLink::Connected, 2),
            "a bonded phone reconnecting is no new pairing"
        );
        takeover.linked(PhoneLink::Confirming { digits: 1 }, 3);
        takeover.linked(PhoneLink::Connected, 4);
        assert!(takeover.dismiss());
        assert_eq!(takeover.shown(), None);
    }
}
