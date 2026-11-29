//! The phone's bond: the pairing policy, the bond table's convergence to
//! the one bond the application holds, and the bond's persisted bytes. Pure;
//! `bluetooth.rs` feeds it the stack's events and applies what it decides.

use core::num::NonZeroU128;
use device_api::server::{Bond, Phone, PhoneLink};

/// The stack's bond table: the phone's bond, and a new phone's beside it
/// until the application saves the new one.
pub const BONDS: usize = 2;
/// A connection that has neither encrypted with the bond nor started a
/// pairing by then ends, so no central holds the one phone link for good.
pub const PROOF_MS: u64 = 30_000;

/// The device's static random identity address, little-endian as the stack
/// takes it, from its factory Bluetooth MAC (most significant byte first,
/// as the eFuse reads). Static random addresses carry `0b11` in their two
/// top bits.
pub fn identity(mac: [u8; 6]) -> [u8; 6] {
    let mut address = mac;
    address.reverse();
    address[5] |= 0xc0;
    address
}

/// One phone connection's pairing, from its connect to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pairing {
    /// Neither paired nor encrypted with a bond: the link ends at
    /// `deadline` (ms).
    Unproven { deadline: u64 },
    /// The central's digits were confirmed while the window was open. The
    /// stack exchanges keys and stores the bond before it reports the end,
    /// so the table is left alone, and the bond it completes is kept
    /// whatever the window does meanwhile: Pair new closes it as soon as
    /// the phone connects.
    Confirming { digits: u32 },
    /// Encrypted and authenticated with this bond.
    Bonded(Bond),
    /// The central paired outside the window or without authentication:
    /// the link ends.
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Confirm {
        digits: u32,
    },
    /// The link encrypted, with the stored bond it used, if any. A pairing
    /// encrypts before it completes.
    Encrypted {
        authenticated: bool,
        bond: Option<Bond>,
    },
    Complete {
        authenticated: bool,
        bond: Option<Bond>,
    },
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Answer the stack's Numeric Comparison.
    Confirm {
        accept: bool,
    },
    /// The phone holds the link: subscribe it to the revision, and publish
    /// a bond it just made.
    Bonded {
        fresh: Option<Bond>,
    },
    None,
}

impl Pairing {
    pub fn connected(now: u64) -> Self {
        Self::Unproven {
            deadline: now.saturating_add(PROOF_MS),
        }
    }

    /// The pairing policy: the next state and what the driver does, given
    /// the bond and the window the application holds.
    pub fn on(self, event: Event, phone: Phone, now: u64) -> (Self, Action) {
        match (self, event) {
            (_, Event::Confirm { digits }) if phone.pairable => (
                Self::Confirming { digits },
                Action::Confirm { accept: true },
            ),
            (_, Event::Confirm { .. }) => (Self::Refused, Action::Confirm { accept: false }),
            (
                Self::Unproven { .. },
                Event::Encrypted {
                    bond: Some(bond), ..
                },
            ) if let_go(phone) == Some(bond) => (Self::Refused, Action::None),
            (
                Self::Unproven { .. },
                Event::Encrypted {
                    authenticated: true,
                    bond: Some(bond),
                },
            ) => (Self::Bonded(bond), Action::Bonded { fresh: None }),
            (
                Self::Confirming { .. },
                Event::Complete {
                    authenticated: true,
                    bond: Some(bond),
                },
            ) => (Self::Bonded(bond), Action::Bonded { fresh: Some(bond) }),
            (_, Event::Complete { .. }) => (Self::Refused, Action::None),
            (Self::Confirming { .. }, Event::Failed) => (Self::connected(now), Action::None),
            (held, Event::Encrypted { .. } | Event::Failed) => (held, Action::None),
        }
    }

    pub fn link(self) -> PhoneLink {
        match self {
            Self::Unproven { .. } | Self::Refused => PhoneLink::Advertising,
            Self::Confirming { digits } => PhoneLink::Confirming { digits },
            Self::Bonded(_) => PhoneLink::Connected,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub remove: heapless::Vec<Bond, BONDS>,
    pub add: Option<Bond>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No phone link is wanted: no advertising, no connection.
    Off,
    /// Advertise, or hold the connection.
    Hold,
    /// End the phone's connection.
    End(End),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// No bond and no window, or the radio is suspended.
    Unwanted,
    /// The connected phone's bond is no longer the application's.
    Forgotten,
    /// Neither encrypted with the bond nor pairing by its deadline.
    Unproven,
    Refused,
    /// Pair new is open: the bonded phone lets go of the link.
    LetGo,
}

/// The bond whose phone lets go of the link while Pair new is open, the
/// window beside a bond, so that a new phone sees the device advertise. The
/// bond stays stored until a new one replaces it, and its phone reconnects
/// once the window shuts.
fn let_go(phone: Phone) -> Option<Bond> {
    phone.bond.filter(|_| phone.pairable)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    pub plan: Plan,
    pub outcome: Outcome,
}

/// One converge step, every 200 ms: the bond table toward the bond the
/// application holds, and whether the phone's link (`link`, none while
/// advertising or off) goes on.
pub fn converge(
    table: impl IntoIterator<Item = Bond>,
    phone: Phone,
    radio_on: bool,
    link: Option<Pairing>,
    now: u64,
) -> Step {
    let plan = match link {
        Some(Pairing::Confirming { .. }) => Plan::default(),
        _ => reconcile(table, phone.bond),
    };
    let wanted = radio_on && (phone.bond.is_some() || phone.pairable);
    let outcome = match link {
        None if wanted => Outcome::Hold,
        None => Outcome::Off,
        Some(_) if !wanted => Outcome::End(End::Unwanted),
        Some(Pairing::Bonded(bond)) if plan.remove.contains(&bond) => Outcome::End(End::Forgotten),
        Some(Pairing::Bonded(bond)) if let_go(phone) == Some(bond) => Outcome::End(End::LetGo),
        Some(Pairing::Unproven { deadline }) if now >= deadline => Outcome::End(End::Unproven),
        Some(Pairing::Refused) => Outcome::End(End::Refused),
        Some(_) => Outcome::Hold,
    };
    Step { plan, outcome }
}

fn reconcile(table: impl IntoIterator<Item = Bond>, wanted: Option<Bond>) -> Plan {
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

/// One bond's keys in plain fields; the driver maps them to and from the
/// stack's `BondInformation`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Keys {
    pub random_address: bool,
    pub address: [u8; 6],
    pub irk: Option<NonZeroU128>,
    pub ltk: u128,
    pub level: Level,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Unencrypted,
    Encrypted,
    Authenticated,
}

/// Where each field sits in the persisted [`Bond`]. Frozen: the settings
/// hold these bytes, so a change bumps the settings version.
mod at {
    use core::ops::Range;

    pub(super) const RANDOM_ADDRESS: usize = 0;
    pub(super) const ADDRESS: Range<usize> = 1..7;
    pub(super) const HAS_IRK: usize = 7;
    pub(super) const IRK: Range<usize> = 8..24;
    pub(super) const LTK: Range<usize> = 24..40;
    pub(super) const LEVEL: usize = 40;
}

const _: () = assert!(at::LEVEL + 1 == Bond::BYTES);

impl Keys {
    pub fn bond(&self) -> Bond {
        let mut bytes = [0; Bond::BYTES];
        bytes[at::RANDOM_ADDRESS] = u8::from(self.random_address);
        bytes[at::ADDRESS].copy_from_slice(&self.address);
        if let Some(irk) = self.irk {
            bytes[at::HAS_IRK] = 1;
            bytes[at::IRK].copy_from_slice(&irk.get().to_le_bytes());
        }
        bytes[at::LTK].copy_from_slice(&self.ltk.to_le_bytes());
        bytes[at::LEVEL] = match self.level {
            Level::Unencrypted => 0,
            Level::Encrypted => 1,
            Level::Authenticated => 2,
        };
        Bond(bytes)
    }

    pub fn of(bond: &Bond) -> Self {
        let bytes = &bond.0;
        let u128_at = |range: core::ops::Range<usize>| {
            let mut le = [0; 16];
            le.copy_from_slice(&bytes[range]);
            u128::from_le_bytes(le)
        };
        let mut address = [0; 6];
        address.copy_from_slice(&bytes[at::ADDRESS]);
        Self {
            random_address: bytes[at::RANDOM_ADDRESS] == 1,
            address,
            irk: NonZeroU128::new(u128_at(at::IRK)).filter(|_| bytes[at::HAS_IRK] == 1),
            ltk: u128_at(at::LTK),
            level: match bytes[at::LEVEL] {
                2 => Level::Authenticated,
                1 => Level::Encrypted,
                _ => Level::Unencrypted,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bond(byte: u8) -> Bond {
        Bond([byte; Bond::BYTES])
    }

    const OLD: u8 = 1;
    const NEW: u8 = 2;

    fn phone(bond: Option<Bond>, pairable: bool) -> Phone {
        Phone { bond, pairable }
    }

    /// Feed events to a connection made at 0, as the driver does.
    fn run(phone: Phone, events: &[Event]) -> (Pairing, heapless::Vec<Action, 8>) {
        let mut pairing = Pairing::connected(0);
        let mut actions = heapless::Vec::new();
        for event in events {
            let (next, action) = pairing.on(*event, phone, 0);
            pairing = next;
            actions.push(action).unwrap();
        }
        (pairing, actions)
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
        let (pairing, actions) = run(phone(None, true), &[confirm]);
        assert_eq!(pairing, Pairing::Confirming { digits: 123_456 });
        assert_eq!(pairing.link(), PhoneLink::Confirming { digits: 123_456 });
        assert_eq!(actions, [Action::Confirm { accept: true }]);
        let (pairing, actions) = run(phone(Some(bond(OLD)), false), &[confirm]);
        assert_eq!(pairing, Pairing::Refused);
        assert_eq!(actions, [Action::Confirm { accept: false }]);
    }

    #[test]
    fn a_pairing_that_encrypts_before_it_completes_is_kept_once_the_window_shuts() {
        // Pair new: the old phone's bond stands, the new phone confirms in
        // the window, its link encrypts before the keys are exchanged, and
        // the window shuts before the stack reports the end.
        let mut pairing = Pairing::connected(0);
        let steps = [
            (Event::Confirm { digits: 7 }, true),
            (
                Event::Encrypted {
                    authenticated: true,
                    bond: None,
                },
                true,
            ),
            (
                Event::Complete {
                    authenticated: true,
                    bond: Some(bond(NEW)),
                },
                false,
            ),
        ];
        let mut links = heapless::Vec::<PhoneLink, 3>::new();
        let mut last = Action::None;
        for (event, pairable) in steps {
            (pairing, last) = pairing.on(event, phone(Some(bond(OLD)), pairable), 0);
            links.push(pairing.link()).unwrap();
        }
        assert_eq!(
            links,
            [
                PhoneLink::Confirming { digits: 7 },
                PhoneLink::Confirming { digits: 7 },
                PhoneLink::Connected,
            ],
            "connected only once the pairing completes"
        );
        assert_eq!(
            last,
            Action::Bonded {
                fresh: Some(bond(NEW))
            }
        );
        let table = [bond(OLD), bond(NEW)];
        let mid_pairing = converge(
            table,
            phone(Some(bond(OLD)), true),
            true,
            Some(Pairing::Confirming { digits: 7 }),
            1,
        );
        assert_eq!(mid_pairing.plan, Plan::default(), "table untouched");
        assert_eq!(mid_pairing.outcome, Outcome::Hold);
    }

    #[test]
    fn pair_new_keeps_the_new_phone_connected_and_removes_the_old_bond() {
        let step = converge(
            [bond(OLD), bond(NEW)],
            phone(Some(bond(NEW)), false),
            true,
            Some(Pairing::Bonded(bond(NEW))),
            1,
        );
        assert_eq!(step.plan.remove.as_slice(), &[bond(OLD)]);
        assert_eq!(step.plan.add, None);
        assert_eq!(step.outcome, Outcome::Hold);
    }

    #[test]
    fn a_forgotten_phone_is_disconnected() {
        let step = converge(
            [bond(OLD)],
            phone(None, true),
            true,
            Some(Pairing::Bonded(bond(OLD))),
            1,
        );
        assert_eq!(step.plan.remove.as_slice(), &[bond(OLD)]);
        assert_eq!(step.outcome, Outcome::End(End::Forgotten));
    }

    #[test]
    fn a_bonded_phone_reconnects_with_its_stored_bond() {
        let (pairing, actions) = run(
            phone(Some(bond(OLD)), false),
            &[Event::Encrypted {
                authenticated: true,
                bond: Some(bond(OLD)),
            }],
        );
        assert_eq!(pairing, Pairing::Bonded(bond(OLD)));
        assert_eq!(actions, [Action::Bonded { fresh: None }]);
        let (unauthenticated, _) = run(
            phone(Some(bond(OLD)), false),
            &[Event::Encrypted {
                authenticated: false,
                bond: Some(bond(OLD)),
            }],
        );
        assert_eq!(unauthenticated, Pairing::connected(0));
    }

    #[test]
    fn an_unauthenticated_central_is_dropped_after_its_deadline_unless_pairing() {
        let at = |pairing, now| {
            converge(
                [bond(OLD)],
                phone(Some(bond(OLD)), false),
                true,
                Some(pairing),
                now,
            )
            .outcome
        };
        let connected = Pairing::connected(0);
        assert_eq!(at(connected, PROOF_MS - 1), Outcome::Hold);
        assert_eq!(at(connected, PROOF_MS), Outcome::End(End::Unproven));
        let confirming = Pairing::Confirming { digits: 1 };
        assert_eq!(at(confirming, 10 * PROOF_MS), Outcome::Hold);
        let (failed, _) = confirming.on(Event::Failed, phone(None, true), 10 * PROOF_MS);
        assert_eq!(at(failed, 11 * PROOF_MS - 1), Outcome::Hold);
        assert_eq!(at(failed, 11 * PROOF_MS), Outcome::End(End::Unproven));
    }

    #[test]
    fn a_pairing_without_a_confirm_or_authentication_is_refused() {
        let unconfirmed = run(
            phone(None, true),
            &[Event::Complete {
                authenticated: true,
                bond: Some(bond(NEW)),
            }],
        );
        assert_eq!(unconfirmed.0, Pairing::Refused);
        let just_works = run(
            phone(None, true),
            &[
                Event::Confirm { digits: 1 },
                Event::Complete {
                    authenticated: false,
                    bond: Some(bond(NEW)),
                },
            ],
        );
        assert_eq!(just_works.0, Pairing::Refused);
        assert_eq!(just_works.1[1], Action::None, "nothing published");
        let step = converge(
            [bond(NEW)],
            phone(None, true),
            true,
            Some(Pairing::Refused),
            1,
        );
        assert_eq!(step.plan.remove.as_slice(), &[bond(NEW)]);
        assert_eq!(step.outcome, Outcome::End(End::Refused));
    }

    #[test]
    fn pair_new_ends_the_bonded_phones_link_and_keeps_its_bond() {
        let step = converge(
            [bond(OLD)],
            phone(Some(bond(OLD)), true),
            true,
            Some(Pairing::Bonded(bond(OLD))),
            1,
        );
        assert_eq!(step.plan, Plan::default(), "the old bond stays stored");
        assert_eq!(step.outcome, Outcome::End(End::LetGo));
    }

    #[test]
    fn the_bonded_phone_is_refused_while_pair_new_is_open_and_held_once_it_shuts() {
        let reconnect = [Event::Encrypted {
            authenticated: true,
            bond: Some(bond(OLD)),
        }];
        let (refused, actions) = run(phone(Some(bond(OLD)), true), &reconnect);
        assert_eq!(refused, Pairing::Refused);
        assert_eq!(
            refused.link(),
            PhoneLink::Advertising,
            "never shown connected"
        );
        assert_eq!(actions, [Action::None], "not subscribed");
        let step = converge(
            [bond(OLD)],
            phone(Some(bond(OLD)), true),
            true,
            Some(refused),
            1,
        );
        assert_eq!(step.plan, Plan::default());
        assert_eq!(step.outcome, Outcome::End(End::Refused));

        let (held, actions) = run(phone(Some(bond(OLD)), false), &reconnect);
        assert_eq!(held, Pairing::Bonded(bond(OLD)));
        assert_eq!(actions, [Action::Bonded { fresh: None }]);
        let step = converge(
            [bond(OLD)],
            phone(Some(bond(OLD)), false),
            true,
            Some(held),
            1,
        );
        assert_eq!(step.outcome, Outcome::Hold, "the window shut: held again");
    }

    #[test]
    fn the_first_pairing_window_lets_no_phone_go() {
        let step = converge(
            [],
            phone(None, true),
            true,
            Some(Pairing::Bonded(bond(NEW))),
            1,
        );
        assert_eq!(step.outcome, Outcome::Hold, "no bond, nothing to let go");
    }

    #[test]
    fn the_link_is_wanted_only_with_a_bond_or_the_window_and_the_radio_on() {
        let outcome = |phone, radio_on, link| converge([], phone, radio_on, link, 0).outcome;
        assert_eq!(outcome(phone(None, false), true, None), Outcome::Off);
        assert_eq!(outcome(phone(None, true), true, None), Outcome::Hold);
        assert_eq!(
            outcome(phone(Some(bond(OLD)), false), true, None),
            Outcome::Hold
        );
        assert_eq!(
            outcome(phone(Some(bond(OLD)), false), false, None),
            Outcome::Off
        );
        assert_eq!(
            outcome(phone(None, false), true, Some(Pairing::connected(0))),
            Outcome::End(End::Unwanted)
        );
    }

    #[test]
    fn the_table_converges_to_the_wanted_bond_and_then_stays() {
        let plan = |table: &[Bond], wanted| {
            converge(table.iter().copied(), phone(wanted, false), true, None, 0).plan
        };
        assert_eq!(
            plan(&[bond(1), bond(2)], Some(bond(2))).remove.as_slice(),
            &[bond(1)]
        );
        assert_eq!(plan(&[bond(2)], Some(bond(2))), Plan::default());
        assert_eq!(plan(&[], Some(bond(3))).add, Some(bond(3)));
        assert_eq!(plan(&[bond(3)], None).remove.as_slice(), &[bond(3)]);
        assert_eq!(plan(&[], None), Plan::default());
    }

    #[test]
    fn the_persisted_bond_layout_is_frozen() {
        let keys = Keys {
            random_address: true,
            address: [1, 2, 3, 4, 5, 0xc6],
            irk: NonZeroU128::new(0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100),
            ltk: 0x1f1e_1d1c_1b1a_1918_1716_1514_1312_1110,
            level: Level::Authenticated,
        };
        let mut expected = [0u8; Bond::BYTES];
        expected[0] = 1;
        expected[1..7].copy_from_slice(&[1, 2, 3, 4, 5, 0xc6]);
        expected[7] = 1;
        for i in 0..16 {
            expected[8 + i] = i as u8;
            expected[24 + i] = 0x10 + i as u8;
        }
        expected[40] = 2;
        assert_eq!(keys.bond(), Bond(expected));
        assert_eq!(Keys::of(&keys.bond()), keys);
        let public = Keys {
            random_address: false,
            irk: None,
            level: Level::Encrypted,
            ..keys
        };
        assert_eq!(Keys::of(&public.bond()), public);
        assert_eq!(public.bond().0[7..24], [0; 17], "no IRK, no IRK bytes");
    }
}
