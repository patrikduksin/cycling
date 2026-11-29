//! The phone's Bluetooth bond, apart from the stack: the device's identity
//! address, what a pairing event does, and how the stack's bond table
//! follows the one bond the application holds. Pure, so the host tests it.

use device_api::server::Bond;

/// The device's static random identity address, little-endian as the stack
/// takes it, from its factory Bluetooth MAC (most significant byte first,
/// as the eFuse reads). Static random addresses carry `0b11` in their two
/// top bits; the rest stays the unit's own, so each C606 keeps one
/// identity across boots and flashes and no two share one.
pub fn identity(mac: [u8; 6]) -> [u8; 6] {
    let mut address = mac;
    address.reverse();
    address[5] |= 0xc0;
    address
}

/// A pairing event the stack reports on the phone's connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Numeric Comparison: both sides show these digits.
    Confirm { digits: u32 },
    /// Pairing finished: whether the link is MITM-authenticated, and the
    /// bond the stack made, if the peer bonds.
    Complete {
        authenticated: bool,
        bond: Option<Bond>,
    },
}

/// What the driver does with an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Show the digits and confirm them.
    Accept { digits: u32 },
    /// Refuse: the window is closed.
    Refuse,
    /// Hand the new bond to the application.
    Publish(Bond),
    /// Nothing to keep: the link may stay, but no bond is published.
    Ignore,
}

/// The pairing policy. The stack refuses a pairing request outside the
/// window and every Just Works pairing (the vendor patch); this is the
/// second check at the confirm, and the rule that only an authenticated
/// bond made inside the window reaches the application.
pub fn decide(pairable: bool, event: Event) -> Action {
    match event {
        Event::Confirm { digits } if pairable => Action::Accept { digits },
        Event::Confirm { .. } => Action::Refuse,
        Event::Complete {
            authenticated: true,
            bond: Some(bond),
        } if pairable => Action::Publish(bond),
        Event::Complete { .. } => Action::Ignore,
    }
}

/// How the stack's table becomes the wanted bond: the entries to remove and
/// the one to add. Running it on the table it produced plans nothing.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub remove: heapless::Vec<Bond, 4>,
    pub add: Option<Bond>,
}

pub fn reconcile(table: impl IntoIterator<Item = Bond>, wanted: Option<Bond>) -> Plan {
    let mut plan = Plan {
        remove: heapless::Vec::new(),
        add: wanted,
    };
    for bond in table {
        if Some(bond) == wanted {
            plan.add = None;
        } else {
            let _ = plan.remove.push(bond);
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bond(byte: u8) -> Bond {
        Bond([byte; Bond::BYTES])
    }

    #[test]
    fn the_identity_is_the_factory_mac_reversed_with_the_static_random_bits() {
        assert_eq!(
            identity([0x34, 0x85, 0x18, 0x01, 0x02, 0x03]),
            [0x03, 0x02, 0x01, 0x18, 0x85, 0xf4]
        );
        assert_eq!(identity([0; 6]), [0, 0, 0, 0, 0, 0xc0]);
        assert_ne!(
            identity([0x34, 0x85, 0x18, 0x01, 0x02, 0x03]),
            identity([0x34, 0x85, 0x18, 0x01, 0x02, 0x04])
        );
    }

    #[test]
    fn digits_are_confirmed_only_while_the_window_is_open() {
        let confirm = Event::Confirm { digits: 123_456 };
        assert_eq!(decide(true, confirm), Action::Accept { digits: 123_456 });
        assert_eq!(decide(false, confirm), Action::Refuse);
    }

    #[test]
    fn only_an_authenticated_bond_made_in_the_window_is_published() {
        let made = |authenticated, bond| Event::Complete {
            authenticated,
            bond,
        };
        assert_eq!(
            decide(true, made(true, Some(bond(1)))),
            Action::Publish(bond(1))
        );
        assert_eq!(decide(true, made(false, Some(bond(1)))), Action::Ignore);
        assert_eq!(decide(true, made(true, None)), Action::Ignore);
        assert_eq!(decide(false, made(true, Some(bond(1)))), Action::Ignore);
    }

    #[test]
    fn the_table_converges_to_the_wanted_bond_and_then_stays() {
        let plan = reconcile([bond(1), bond(2)], Some(bond(2)));
        assert_eq!(plan.remove.as_slice(), &[bond(1)]);
        assert_eq!(plan.add, None);
        assert_eq!(reconcile([bond(2)], Some(bond(2))), Plan::default());
        let plan = reconcile([], Some(bond(3)));
        assert_eq!(plan.add, Some(bond(3)));
        let forgotten = reconcile([bond(3)], None);
        assert_eq!(forgotten.remove.as_slice(), &[bond(3)]);
        assert_eq!(reconcile([], None), Plan::default());
    }
}
