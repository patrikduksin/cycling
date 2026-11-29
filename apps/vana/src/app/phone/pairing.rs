//! Bonding with the VANA iPhone app over LE Secure Connections. The device
//! pairs only inside the pairing window: while it holds no bond, or while
//! the Phone page is open on Pair new. The phone and the device show the
//! same six digits (Numeric Comparison); the rider confirms them on the
//! phone and the device confirms by itself. The device hands VANA the new
//! bond, which the shell saves with its settings in place of the one
//! before: one phone at a time. While a bond is held VANA serves the
//! phone's Bluetooth requests, through rides too.
use super::Runtime;
use core::fmt::Write;
use device_api::server::{Bond, Phone, PhoneLink};
use firmware_services::why;
use firmware_shell::shell::Shell;

/// The bond the shell holds, and the change to it waiting for a save.
#[derive(Default)]
pub(super) struct Pairings {
    saved: Option<Bond>,
    /// A new bond the device made, until the shell saved it.
    fresh: Option<Bond>,
    /// The rider forgot the phone: the shell clears the bond on the next
    /// pass.
    forget: bool,
}

impl Pairings {
    pub(super) fn forget(&mut self) {
        self.fresh = None;
        self.forget = true;
    }

    /// The bond the transport follows: the new one until it is saved, none
    /// once forgotten, else the saved one.
    pub(super) fn standing(&self) -> Option<Bond> {
        match (self.fresh, self.forget) {
            (Some(fresh), _) => Some(fresh),
            (None, true) => None,
            (None, false) => self.saved,
        }
    }
}

impl Runtime {
    /// What the device's phone transport follows every pass: the bond, and
    /// the pairing window, open while there is no bond or the Phone page is
    /// open on Pair new.
    pub fn phone(&self) -> Phone {
        let bond = self.phone.pairing.standing();
        Phone {
            bond,
            pairable: bond.is_none() || self.phone.page.pairing_new(),
        }
    }

    /// The device made a new bond with a phone: save it on the next pass,
    /// in place of the one before.
    pub fn bonded(&mut self, bond: Bond) {
        if self.phone.pairing.standing() != Some(bond) {
            self.phone.pairing.fresh = Some(bond);
            self.phone.pairing.forget = false;
        }
    }

    /// What `PHONE` reports of the pairing: whether a phone is bonded, its
    /// link, and the digits while a phone confirms them.
    pub(in crate::app) fn write_paired(&self, output: &mut impl Write) -> core::fmt::Result {
        let paired = if self.phone.pairing.standing().is_some() {
            "yes"
        } else {
            "none"
        };
        write!(output, " paired={paired} link={}", self.phone.link.name())?;
        if let PhoneLink::Confirming { digits } = self.phone.link {
            write!(output, " digits={digits:06}")?;
        }
        Ok(())
    }

    /// Save a new bond, or clear a forgotten one, through the shell, once,
    /// and follow the bond the shell holds.
    #[inline(never)]
    pub(in crate::app) fn save_pairing<D, I, P, B>(&mut self, shell: &mut Shell<D, I, P, B>)
    where
        D: device_api::display::Display,
        I: device_api::input::InputSource,
        P: device_api::power::Power,
        B: device_api::storage::OwnedFlash,
    {
        if let Some(fresh) = self.phone.pairing.fresh.take() {
            let saved = shell.save_bond(Some(fresh));
            why!("phone.bonded", saved);
            log::info!(target: "phone", "VANA_PHONE bonded saved={saved}");
        }
        if core::mem::take(&mut self.phone.pairing.forget) {
            let saved = shell.save_bond(None);
            why!("phone.forgotten", saved);
            log::info!(target: "phone", "VANA_PHONE forgotten saved={saved}");
        }
        self.phone.pairing.saved = shell.settings.bond;
        shell.hold_full_light(self.pairing_takeover().is_some());
    }

    /// Use the bond the shell holds.
    #[cfg(test)]
    pub(in crate::app) fn follow_bond(&mut self, bond: Option<Bond>) {
        self.phone.pairing.saved = bond;
    }
}
