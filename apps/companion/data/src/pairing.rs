//! Whether this iPhone and the bike computer are paired, and what the Swift
//! module is told to do about it. Swift reports what iOS said as `Event`s
//! and carries out the `Op`s this machine gives; it decides nothing.

use crate::state::{Event, Unbond};

/// How the Swift module finds the bike computer, chosen once per process.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Discovery {
    /// Core Bluetooth scans for the sync service; iOS pairs on the first read.
    #[default]
    Scan,
    /// iOS's accessory sheet sets the bike computer up (iOS 18 and the
    /// bundle's `NSAccessorySetupKitSupports`); `accessory` while iOS holds one.
    Sheet { accessory: bool },
}

/// The discovery mode as the Swift module says it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Scan,
    Sheet,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Bonding {
    #[default]
    Unpaired,
    /// The accessory sheet is asked for or on screen.
    Offering,
    /// Pair Again through the sheet: iOS removes the accessory it holds,
    /// and with it its keys, before the sheet sets the bike computer up again.
    Replacing,
    /// Connected without a bond: iOS asks the rider to confirm the code.
    Confirming,
    Bonded,
    /// iOS keeps its copy until the rider forgets VANA in Settings.
    Lost,
    Refused,
    /// The rider forgot the bike computer on this iPhone.
    Forgotten(Heard),
}

/// What the bike computer made of a forget.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Heard {
    Forgot,
    /// Not reached, or it refused: it still holds this iPhone's bond.
    Kept,
}

/// What the Swift module is told to do, in order, with its next request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    /// Connect to the bike computer and keep a pending connect while away.
    Look,
    /// Let it go: no connect, and forget the peripheral kept for restore.
    Rest,
    /// Show the accessory sheet.
    Offer,
    /// Remove the accessory from iOS, and its keys with it.
    Remove,
}

impl Op {
    pub fn word(self) -> &'static str {
        match self {
            Op::Look => "look",
            Op::Rest => "rest",
            Op::Offer => "offer",
            Op::Remove => "remove",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SheetFailure {
    pub domain: String,
    pub code: i64,
}

#[derive(Debug, Default)]
pub struct Pairing {
    pub bond: Bonding,
    pub discovery: Discovery,
    /// Why iOS last refused to show the sheet, until it sets an accessory up.
    pub sheet_failed: Option<SheetFailure>,
    orders: Vec<Op>,
}

impl Bonding {
    pub fn kept(self) -> Option<&'static str> {
        match self {
            Bonding::Unpaired | Bonding::Offering | Bonding::Replacing | Bonding::Confirming => None,
            Bonding::Bonded => Some("bonded"),
            Bonding::Lost => Some("lost"),
            Bonding::Refused => Some("refused"),
            Bonding::Forgotten(Heard::Forgot) => Some("forgot"),
            Bonding::Forgotten(Heard::Kept) => Some("kept"),
        }
    }

    pub fn read(word: Option<&str>) -> Bonding {
        match word {
            Some("bonded") => Bonding::Bonded,
            Some("lost") => Bonding::Lost,
            Some("refused") => Bonding::Refused,
            Some("forgot") => Bonding::Forgotten(Heard::Forgot),
            Some("kept") => Bonding::Forgotten(Heard::Kept),
            _ => Bonding::Unpaired,
        }
    }

    /// The link stays down until the rider taps Pair Again.
    pub fn rests(self) -> bool {
        matches!(self, Bonding::Lost | Bonding::Refused | Bonding::Forgotten(_))
    }

    /// The Device tab's line while there is no bond, and whether it is a failure.
    pub fn line(self, discovery: Discovery, failed: Option<&SheetFailure>) -> (String, bool) {
        let sheet = matches!(discovery, Discovery::Sheet { .. });
        if let (Bonding::Unpaired, true, Some(f)) = (self, sheet, failed) {
            return (format!("Your phone did not show the pairing card ({} {}). Tap Pair Again.", f.domain, f.code), true);
        }
        let (line, failure) = match (self, sheet) {
            (Bonding::Unpaired, false) => ("Bring the bike computer close and keep VANA open.", false),
            (Bonding::Unpaired, true) => ("Bring the bike computer close and tap Pair Again.", false),
            (Bonding::Offering, _) => ("Tap Set Up on the card your phone shows.", false),
            (Bonding::Replacing, _) => ("Your phone is removing the old pairing. The card to set it up comes next.", false),
            (Bonding::Confirming, false) => ("Tap Pair when your phone asks. The bike computer shows the same code.", false),
            (Bonding::Confirming, true) => ("Tap Confirm Code when your phone asks. The bike computer shows the same code.", false),
            (Bonding::Lost, false) => ("The bike computer forgot this phone. In your phone’s Bluetooth settings, forget Bike Computer, then tap Pair Again.", true),
            (Bonding::Lost, true) => ("The bike computer forgot this phone. Tap Pair Again to set it up once more.", true),
            (Bonding::Refused, _) => ("The bike computer did not pair. On it, open Phone and tap Forget, then tap Pair Again.", true),
            (Bonding::Forgotten(Heard::Forgot), false) => ("Forgotten. To pair again, forget Bike Computer in your phone’s Bluetooth settings, then tap Pair Again.", false),
            (Bonding::Forgotten(Heard::Forgot), true) => ("Forgotten. Tap Pair Again to set the bike computer up once more.", false),
            (Bonding::Forgotten(Heard::Kept), _) => ("The bike computer was not reached and still knows this phone. On it, open Phone and tap Forget.", true),
            (Bonding::Bonded, _) => ("", false),
        };
        (line.to_string(), failure)
    }
}

impl Pairing {
    #[cfg(test)]
    pub fn at(bond: Bonding, discovery: Discovery) -> Pairing {
        Pairing { bond, discovery, ..Pairing::default() }
    }

    pub fn paired(&self) -> bool {
        self.bond == Bonding::Bonded
    }

    /// The Device tab offers Pair Again: through the sheet whenever there is
    /// no bond; a scan looks by itself, so only once the link rests.
    pub fn again(&self) -> bool {
        match (self.bond, self.discovery) {
            (Bonding::Bonded | Bonding::Confirming, _) => false,
            (_, Discovery::Sheet { .. }) => true,
            (bond, Discovery::Scan) => bond.rests(),
        }
    }

    pub fn line(&self) -> (String, bool) {
        self.bond.line(self.discovery, self.sheet_failed.as_ref())
    }

    pub fn has_orders(&self) -> bool {
        !self.orders.is_empty()
    }

    pub fn take_orders(&mut self) -> Vec<Op> {
        std::mem::take(&mut self.orders)
    }

    fn order(&mut self, ops: &[Op]) {
        self.orders.extend_from_slice(ops);
    }

    fn accessory(&self) -> Option<bool> {
        match self.discovery {
            Discovery::Scan => None,
            Discovery::Sheet { accessory } => Some(accessory),
        }
    }

    /// The posture the link should hold: asserted each time a data module
    /// hears the mode, so the module converges on it whatever it did before.
    fn hold(&mut self) {
        match (self.bond.rests(), self.discovery) {
            (true, _) => self.order(&[Op::Rest]),
            (false, Discovery::Scan) => self.order(&[Op::Look]),
            (false, Discovery::Sheet { .. }) => {}
        }
    }

    fn offer(&mut self) {
        self.bond = Bonding::Offering;
        self.order(&[Op::Offer]);
    }

    pub fn on(&mut self, event: &Event) {
        use Bonding::*;
        match event {
            Event::Mode(mode) => {
                self.discovery = match (mode, self.discovery) {
                    (Mode::Scan, _) => Discovery::Scan,
                    (Mode::Sheet, Discovery::Sheet { accessory }) => Discovery::Sheet { accessory },
                    (Mode::Sheet, Discovery::Scan) => Discovery::Sheet { accessory: false },
                };
                self.hold();
            }
            Event::Accessory(held) => {
                if let Discovery::Sheet { accessory } = &mut self.discovery {
                    *accessory = *held;
                }
                match (*held, self.bond) {
                    (false, Replacing) => self.offer(),
                    (false, _) => {}
                    (true, Replacing) => {}
                    (true, bond) => {
                        self.sheet_failed = None;
                        if bond == Offering {
                            self.bond = Unpaired;
                        }
                        if !bond.rests() {
                            self.order(&[Op::Look]);
                        }
                    }
                }
            }
            // Unpaired, VANA offers the sheet each time it comes to the
            // front, as AirPods offer theirs: the rider closes it to decline.
            Event::Foreground => {
                if self.accessory() == Some(false) && matches!(self.bond, Unpaired | Lost | Refused | Forgotten(_)) {
                    self.offer();
                }
            }
            Event::SheetShown => {}
            Event::SheetClosed => {
                if self.bond == Offering {
                    self.bond = Unpaired;
                }
            }
            Event::SheetFailed(failure) => {
                self.sheet_failed = Some(failure.clone());
                if self.bond == Offering {
                    self.bond = Unpaired;
                }
            }
            Event::Connected => {
                if matches!(self.bond, Unpaired | Offering) {
                    self.bond = Confirming;
                }
            }
            Event::Disconnected(_) | Event::PoweredOff(_) => {
                if self.bond == Confirming {
                    self.bond = Unpaired;
                }
            }
            Event::Bonded => {
                if matches!(self.bond, Unpaired | Offering | Confirming) {
                    self.bond = Bonded;
                }
            }
            Event::Unbonded(why) => {
                if !matches!(self.bond, Replacing | Forgotten(_)) {
                    self.bond = match why {
                        Unbond::Removed => Lost,
                        Unbond::Refused => Refused,
                    };
                }
                // A pending connect to a bond that failed only fails again.
                self.order(&[Op::Rest]);
            }
            Event::PoweredOn | Event::Revision(_) | Event::Opened(_) | Event::Closed(_) | Event::Missing(_) => {}
        }
    }

    /// The rider tapped Pair Again.
    pub fn pair_again(&mut self) {
        self.sheet_failed = None;
        match self.accessory() {
            None => {
                self.bond = Bonding::Unpaired;
                self.order(&[Op::Look]);
            }
            Some(true) => {
                self.bond = Bonding::Replacing;
                self.order(&[Op::Rest, Op::Remove]);
            }
            Some(false) => self.offer(),
        }
    }

    /// The rider forgot the bike computer; `heard` is what it made of it.
    pub fn forget(&mut self, heard: Heard) {
        self.bond = Bonding::Forgotten(heard);
        self.order(&[Op::Rest]);
        if self.accessory() == Some(true) {
            self.order(&[Op::Remove]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Radio;
    use Bonding::*;

    const SCAN: Discovery = Discovery::Scan;
    const SHEET: Discovery = Discovery::Sheet { accessory: false };
    const SET_UP: Discovery = Discovery::Sheet { accessory: true };

    fn at(bond: Bonding, discovery: Discovery) -> Pairing {
        Pairing::at(bond, discovery)
    }

    fn after(bond: Bonding, discovery: Discovery, event: Event) -> (Bonding, Vec<Op>) {
        let mut p = at(bond, discovery);
        p.on(&event);
        (p.bond, p.take_orders())
    }

    const STATES: [Bonding; 9] = [Unpaired, Offering, Replacing, Confirming, Bonded, Lost, Refused, Forgotten(Heard::Forgot), Forgotten(Heard::Kept)];

    #[test]
    fn every_bonding_under_every_link_event() {
        let events = [
            Event::Connected,
            Event::Bonded,
            Event::Disconnected("CBErrorDomain 6: The connection has timed out unexpectedly.".into()),
            Event::PoweredOff(Radio::Off),
            Event::Unbonded(Unbond::Removed),
            Event::Unbonded(Unbond::Refused),
            Event::Revision(3),
        ];
        let kept = Forgotten(Heard::Kept);
        let forgot = Forgotten(Heard::Forgot);
        #[rustfmt::skip]
        let want = [
            (Unpaired, [Confirming, Bonded, Unpaired, Unpaired, Lost, Refused, Unpaired]),
            (Offering, [Confirming, Bonded, Offering, Offering, Lost, Refused, Offering]),
            (Replacing, [Replacing, Replacing, Replacing, Replacing, Replacing, Replacing, Replacing]),
            (Confirming, [Confirming, Bonded, Unpaired, Unpaired, Lost, Refused, Confirming]),
            (Bonded, [Bonded, Bonded, Bonded, Bonded, Lost, Refused, Bonded]),
            (Lost, [Lost, Lost, Lost, Lost, Lost, Refused, Lost]),
            (Refused, [Refused, Refused, Refused, Refused, Lost, Refused, Refused]),
            (forgot, [forgot, forgot, forgot, forgot, forgot, forgot, forgot]),
            (kept, [kept, kept, kept, kept, kept, kept, kept]),
        ];
        let got: Vec<_> = STATES.iter().map(|s| (*s, events.clone().map(|e| after(*s, SCAN, e).0))).collect();
        assert_eq!(got, want);
        for s in STATES {
            let (_, orders) = after(s, SCAN, Event::Unbonded(Unbond::Removed));
            assert_eq!(orders, [Op::Rest], "{s:?}: a bond that failed is never connected to again by itself");
            let back = Bonding::read(s.kept());
            let launch = if matches!(s, Offering | Replacing | Confirming) { Unpaired } else { s };
            assert_eq!(back, launch, "a launch reads back {s:?}");
        }
    }

    /// Each data module hears the mode first, and the link is told the
    /// posture its bond asks for.
    #[test]
    fn hearing_the_mode_asserts_the_posture() {
        for s in STATES {
            let want: &[Op] = match s.rests() {
                true => &[Op::Rest],
                false => &[Op::Look],
            };
            assert_eq!(after(s, SCAN, Event::Mode(Mode::Scan)).1, want, "{s:?} scan");
            let rest: &[Op] = if s.rests() { &[Op::Rest] } else { &[] };
            assert_eq!(after(s, SCAN, Event::Mode(Mode::Sheet)).1, rest, "{s:?} sheet waits for the accessory");
        }
        let mut p = at(Bonded, SET_UP);
        p.on(&Event::Mode(Mode::Sheet));
        assert_eq!(p.discovery, SET_UP, "hearing the mode again keeps the accessory");
    }

    #[test]
    fn the_sheet_shows_on_each_foreground_while_there_is_no_accessory_and_no_bond() {
        for s in STATES {
            let offered = matches!(s, Unpaired | Lost | Refused | Forgotten(_));
            let want = if offered { (Offering, vec![Op::Offer]) } else { (s, vec![]) };
            assert_eq!(after(s, SHEET, Event::Foreground), want, "{s:?}");
            assert_eq!(after(s, SET_UP, Event::Foreground), (s, vec![]), "{s:?}: an accessory is set up");
            assert_eq!(after(s, SCAN, Event::Foreground), (s, vec![]), "{s:?}: a scan shows no sheet");
        }
    }

    #[test]
    fn set_up_on_the_sheet_connects_and_ios_bonds() {
        let mut p = at(Unpaired, SHEET);
        p.on(&Event::Foreground);
        assert_eq!((p.bond, p.take_orders()), (Offering, vec![Op::Offer]));
        p.on(&Event::SheetShown);
        p.on(&Event::Foreground);
        assert!(p.take_orders().is_empty(), "the sheet on screen is not asked for again");
        p.on(&Event::Accessory(true));
        assert_eq!((p.bond, p.take_orders(), p.discovery), (Unpaired, vec![Op::Look], SET_UP), "no Pair Again: it connects at once");
        p.on(&Event::SheetClosed);
        p.on(&Event::Connected);
        assert_eq!(p.bond, Confirming);
        p.on(&Event::Bonded);
        assert!(p.paired() && !p.again());
    }

    #[test]
    fn closing_the_sheet_declines_and_a_failure_says_why() {
        let mut p = at(Offering, SHEET);
        p.on(&Event::SheetClosed);
        assert_eq!(p.bond, Unpaired);
        p.offer();
        p.on(&Event::SheetFailed(SheetFailure { domain: "ASErrorDomain".into(), code: 550 }));
        assert_eq!(p.bond, Unpaired);
        assert_eq!(p.line(), ("Your phone did not show the pairing card (ASErrorDomain 550). Tap Pair Again.".into(), true));
        p.pair_again();
        assert_eq!((p.sheet_failed.clone(), p.bond), (None, Offering), "Pair Again tries the sheet again");
    }

    #[test]
    fn pair_again_through_each_mode() {
        let mut p = at(Refused, SCAN);
        p.pair_again();
        assert_eq!((p.bond, p.take_orders()), (Unpaired, vec![Op::Look]), "a scan looks once more");

        let mut p = at(Lost, SET_UP);
        p.pair_again();
        assert_eq!((p.bond, p.take_orders()), (Replacing, vec![Op::Rest, Op::Remove]), "iOS forgets the accessory and its keys first");
        p.on(&Event::Accessory(true));
        assert!(p.take_orders().is_empty(), "the old accessory is not connected to while it goes");
        p.on(&Event::Accessory(false));
        assert_eq!((p.bond, p.take_orders()), (Offering, vec![Op::Offer]), "the sheet shows once it went");

        let mut p = at(Unpaired, SHEET);
        p.pair_again();
        assert_eq!((p.bond, p.take_orders()), (Offering, vec![Op::Offer]));
    }

    #[test]
    fn forget_rests_and_says_whether_the_bike_computer_heard() {
        let mut p = at(Bonded, SET_UP);
        p.forget(Heard::Forgot);
        assert_eq!((p.bond, p.take_orders()), (Forgotten(Heard::Forgot), vec![Op::Rest, Op::Remove]));
        let mut p = at(Bonded, SCAN);
        p.forget(Heard::Kept);
        assert_eq!((p.bond, p.take_orders()), (Forgotten(Heard::Kept), vec![Op::Rest]));
        assert_ne!(Forgotten(Heard::Kept).line(SCAN, None), Forgotten(Heard::Forgot).line(SCAN, None));
        assert!(Forgotten(Heard::Kept).line(SCAN, None).1, "a bike computer that kept the bond is a failure to fix");
    }

    #[test]
    fn an_accessory_under_a_resting_bond_is_not_connected_to() {
        for s in [Lost, Refused, Forgotten(Heard::Forgot)] {
            assert_eq!(after(s, SHEET, Event::Accessory(true)), (s, vec![]), "{s:?}");
        }
        assert_eq!(after(Bonded, SHEET, Event::Accessory(true)), (Bonded, vec![Op::Look]), "a launch connects to the bonded accessory");
    }
}
