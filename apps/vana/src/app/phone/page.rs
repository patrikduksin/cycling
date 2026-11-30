use super::Runtime;
use crate::app::navigation::To;
use crate::compose::input::OnPage;
use crate::screens::phone::Shown;
use crate::screens::sheet::PhoneRow;
use crate::screens::workout::Page;
use device_api::server::PhoneLink;
use firmware_services::why;

pub const TICK_MS: u64 = 3_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Window,
    Paired,
    Forget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Stay,
    Close,
    Forget,
}

pub(super) struct Flow {
    state: Option<State>,
}

impl Flow {
    pub(super) const fn new() -> Self {
        Self { state: None }
    }
}

impl Default for Flow {
    fn default() -> Self {
        Self::new()
    }
}

impl Flow {
    fn open(&mut self, paired: bool) -> Step {
        self.state = Some(if paired { State::Paired } else { State::Window });
        Step::Stay
    }

    fn close(&mut self) -> Step {
        self.state = None;
        Step::Close
    }

    fn act(&mut self, act: OnPage) -> Step {
        match (self.state, act) {
            (Some(State::Paired), OnPage::Forget) => {
                self.state = Some(State::Forget);
                Step::Stay
            }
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

    fn tick(&mut self, in_front: bool) -> Step {
        match self.state {
            Some(_) if !in_front => self.close(),
            _ => Step::Stay,
        }
    }

    fn bonded(&mut self) -> Step {
        if self.state == Some(State::Window) {
            return self.close();
        }
        Step::Stay
    }

    fn shown(&self, connected: bool, foreign: bool) -> Option<Shown> {
        Some(match self.state? {
            State::Window if foreign => Shown::Foreign,
            State::Window => Shown::Window,
            State::Paired => Shown::Paired { connected },
            State::Forget => Shown::Forget,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Takeover {
    #[default]
    Off,
    Digits(u32),
    Tick {
        until: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Paired;

impl Takeover {
    fn linked(&mut self, link: PhoneLink, now: u64) -> Option<Paired> {
        let (next, paired) = match (*self, link) {
            (_, PhoneLink::Confirming { digits }) => (Self::Digits(digits), None),
            (Self::Digits(_), PhoneLink::Connected) => (
                Self::Tick {
                    until: now.saturating_add(TICK_MS),
                },
                Some(Paired),
            ),
            (Self::Digits(_), _) => (Self::Off, None),
            (Self::Tick { until }, _) if now >= until => (Self::Off, None),
            (held, _) => (held, None),
        };
        *self = next;
        paired
    }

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
            Self::Tick { .. } => Some(Shown::Tick),
        }
    }
}

impl Runtime {
    pub(in crate::app) fn open_phone_page(&mut self) {
        if self.ride.recording() {
            why!("phone.page_while_riding");
            return;
        }
        let paired = self.phone.bonding.standing().is_some();
        let step = self.phone_flow(|flow| flow.open(paired));
        self.navigation.go(To::Page(Page::Phone));
        self.phone_step(step);
    }

    pub(in crate::app) fn phone_page_act(&mut self, act: OnPage) {
        let step = self.phone_flow(|flow| flow.act(act));
        self.phone_step(step);
    }

    pub(in crate::app) fn tick_phone_page(&mut self) {
        let step = if self.ride.recording() && self.phone.page.state.is_some() {
            self.phone_flow(Flow::close)
        } else {
            let in_front = self.navigation.page() == Page::Phone;
            self.phone_flow(|flow| flow.tick(in_front))
        };
        self.phone_step(step);
    }

    pub(super) fn phone_page_linked(&mut self, link: PhoneLink, now: u64) {
        let before = self.phone.takeover;
        let paired = self.phone.takeover.linked(link, now);
        if before == self.phone.takeover {
            return;
        }
        if before == Takeover::Off {
            self.close_sheet();
        }
        if paired.is_some() {
            why!("phone.paired");
            log::info!(target: "phone", "VANA_PHONE paired");
            let step = self.phone_flow(Flow::bonded);
            self.phone_step(step);
        }
        self.display.redraw();
    }

    pub(super) fn phone_forgot(&mut self) {
        why!("phone.forgotten_by_phone");
        self.phone.bonding.forget();
        if matches!(self.phone.page.state, Some(State::Paired | State::Forget)) {
            let step = self.phone_flow(Flow::close);
            self.phone_step(step);
        }
    }

    pub(in crate::app) fn pairing_takeover(&self) -> Option<Shown> {
        self.phone.takeover.shown()
    }

    pub(in crate::app) fn pairing_key(&mut self) {
        if self.phone.takeover.dismiss() {
            self.display.redraw();
        }
    }

    pub(in crate::app) fn phone_row(&self) -> PhoneRow {
        match self.phone.bonding.standing() {
            None => PhoneRow::NotPaired,
            Some(_) if self.phone_connected() => PhoneRow::Connected,
            Some(_) => PhoneRow::Paired,
        }
    }

    fn phone_connected(&self) -> bool {
        self.phone.link == PhoneLink::Connected
    }

    pub(in crate::app) fn phone_shown(&self) -> Option<Shown> {
        self.pairing_takeover().or_else(|| {
            self.phone
                .page
                .shown(self.phone_connected(), self.phone.bonding.foreign())
        })
    }

    fn phone_flow(&mut self, step: impl FnOnce(&mut Flow) -> Step) -> Step {
        let step = step(&mut self.phone.page);
        if step == Step::Forget {
            self.phone.bonding.forget();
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
        assert_eq!(flow.open(false), Step::Stay);
        flow
    }

    #[test]
    fn unpaired_it_opens_the_pairing_window() {
        let flow = window();
        assert_eq!(flow.shown(false, false), Some(Shown::Window));
        assert_eq!(window().shown(false, true), Some(Shown::Foreign));
    }

    #[test]
    fn back_another_page_and_the_bond_close_the_window() {
        let mut flow = window();
        assert_eq!(flow.act(OnPage::Back), Step::Close);
        assert_eq!(flow.shown(false, false), None);
        let mut flow = window();
        assert_eq!(flow.tick(true), Step::Stay);
        assert_eq!(flow.tick(false), Step::Close);
        let mut flow = window();
        assert_eq!(flow.bonded(), Step::Close, "the bond closes it");
        assert_eq!(flow.shown(false, false), None);
    }

    #[test]
    fn paired_it_opens_on_the_paired_page_with_forget() {
        let mut flow = Flow::default();
        assert_eq!(flow.open(true), Step::Stay);
        assert_eq!(
            flow.shown(true, false),
            Some(Shown::Paired { connected: true })
        );
        assert_eq!(flow.bonded(), Step::Stay, "no window, nothing to close");
        assert_eq!(flow.act(OnPage::Forget), Step::Stay);
        assert_eq!(flow.shown(false, false), Some(Shown::Forget));
        assert_eq!(flow.act(OnPage::Back), Step::Stay, "back to the page");
        assert_eq!(
            flow.shown(false, false),
            Some(Shown::Paired { connected: false })
        );
        flow.act(OnPage::Forget);
        assert_eq!(flow.act(OnPage::Answer(true)), Step::Forget);
        assert_eq!(flow.shown(false, false), None);
    }

    #[test]
    fn the_takeover_shows_the_digits_then_the_tick_once_the_link_comes_up() {
        let mut takeover = Takeover::default();
        assert_eq!(takeover.linked(PhoneLink::Advertising, 0), None);
        assert_eq!(takeover.shown(), None);
        let confirming = PhoneLink::Confirming { digits: 42_917 };
        assert_eq!(takeover.linked(confirming, 1), None);
        assert_eq!(takeover.shown(), Some(Shown::Digits(42_917)));
        assert!(!takeover.dismiss(), "keys leave the digits up");
        assert_eq!(takeover.linked(PhoneLink::Connected, 10), Some(Paired));
        assert_eq!(takeover.shown(), Some(Shown::Tick));
        assert_eq!(
            takeover.linked(PhoneLink::Connected, 10 + TICK_MS - 1),
            None
        );
        assert_eq!(takeover.shown(), Some(Shown::Tick));
        takeover.linked(PhoneLink::Connected, 10 + TICK_MS);
        assert_eq!(takeover.shown(), None);
    }

    #[test]
    fn a_pairing_that_fails_drops_the_digits_and_a_key_closes_the_tick() {
        let mut takeover = Takeover::default();
        takeover.linked(PhoneLink::Confirming { digits: 1 }, 0);
        assert_eq!(takeover.linked(PhoneLink::Advertising, 1), None);
        assert_eq!(takeover.shown(), None);
        assert_eq!(
            takeover.linked(PhoneLink::Connected, 2),
            None,
            "a bonded phone reconnecting is no new pairing"
        );
        takeover.linked(PhoneLink::Confirming { digits: 1 }, 3);
        takeover.linked(PhoneLink::Connected, 4);
        assert!(takeover.dismiss());
        assert_eq!(takeover.shown(), None);
    }
}
