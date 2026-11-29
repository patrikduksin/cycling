use super::Runtime;
use core::fmt::Write;
use device_api::server::{Bond, Phone, PhoneLink};
use firmware_services::why;
use firmware_shell::shell::Shell;

#[derive(Default)]
pub(super) struct Pairings {
    saved: Option<Bond>,
    fresh: Option<Bond>,
    forget: bool,
}

impl Pairings {
    pub(super) fn forget(&mut self) {
        self.fresh = None;
        self.forget = true;
    }

    pub(super) fn standing(&self) -> Option<Bond> {
        match (self.fresh, self.forget) {
            (Some(fresh), _) => Some(fresh),
            (None, true) => None,
            (None, false) => self.saved,
        }
    }
}

impl Runtime {
    pub fn phone(&self) -> Phone {
        let bond = self.phone.pairing.standing();
        Phone {
            bond,
            pairable: bond.is_none() || self.phone.page.pairing_new(),
        }
    }

    pub(super) fn bonded(&mut self, bond: Bond) {
        self.phone.pairing.fresh = Some(bond);
        self.phone.pairing.forget = false;
    }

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

    #[cfg(test)]
    pub(in crate::app) fn follow_bond(&mut self, bond: Option<Bond>) {
        self.phone.pairing.saved = bond;
    }
}
