use super::Runtime;
use core::fmt::Write;
use device_api::server::{Bond, Phone, PhoneLink};
use firmware_services::why;
use firmware_shell::preferences::Source;
use firmware_shell::shell::Shell;

/// A change to the phone's bond, saved through the shell at the end of the
/// pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Bonded(Bond),
    Forgotten,
}

/// The phone's bond. The shell's settings own it; this keeps the settings'
/// bond as of the last save step, for the screens and the driver's hand-off
/// before the pass.
pub(in crate::app) struct Bonding {
    saved: Option<Bond>,
    pending: Option<Change>,
    /// The settings are foreign and save nothing until `FORMAT FOREIGN`:
    /// no new phone can pair.
    foreign: bool,
}

impl Bonding {
    pub(in crate::app) const fn new() -> Self {
        Self {
            saved: None,
            pending: None,
            foreign: false,
        }
    }
}

impl Default for Bonding {
    fn default() -> Self {
        Self::new()
    }
}

impl Bonding {
    pub(super) fn standing(&self) -> Option<Bond> {
        match self.pending {
            Some(Change::Bonded(bond)) => Some(bond),
            Some(Change::Forgotten) => None,
            None => self.saved,
        }
    }

    pub(super) fn forget(&mut self) {
        self.pending = Some(Change::Forgotten);
    }

    pub(super) fn foreign(&self) -> bool {
        self.foreign
    }

    pub(in crate::app) fn follow(&mut self, bond: Option<Bond>, settings: Source) {
        self.saved = bond;
        self.foreign = settings == Source::Foreign;
    }
}

impl Runtime {
    /// What the phone's transport converges to. The window is open only
    /// with no bond, off a ride, and with settings that save.
    pub fn phone(&self) -> Phone {
        let bonding = &self.phone.bonding;
        let bond = bonding.standing();
        Phone {
            bond,
            pairable: bond.is_none() && !self.ride.recording() && !bonding.foreign,
        }
    }

    pub(super) fn bonded(&mut self, bond: Bond) {
        self.phone.bonding.pending = Some(Change::Bonded(bond));
    }

    pub(in crate::app) fn write_bond(&self, output: &mut impl Write) -> core::fmt::Result {
        let paired = if self.phone.bonding.standing().is_some() {
            "yes"
        } else {
            "none"
        };
        write!(output, " paired={paired} link={}", self.phone.link.name())?;
        if let PhoneLink::Confirming { digits } = self.phone.link {
            write!(output, " digits={digits:06}")?;
        }
        if self.phone.bonding.foreign {
            write!(output, " settings=foreign")?;
        }
        Ok(())
    }

    /// Save a bond change through the shell, then follow its settings. A
    /// failed save keeps the change standing in the shell's settings, as
    /// the radio already holds it.
    #[inline(never)]
    pub(in crate::app) fn save_bond<D, I, P, B>(&mut self, shell: &mut Shell<D, I, P, B>)
    where
        D: device_api::display::Display,
        I: device_api::input::InputSource,
        P: device_api::power::Power,
        B: device_api::storage::OwnedFlash,
    {
        match self.phone.bonding.pending.take() {
            Some(Change::Bonded(bond)) => {
                let stored = shell.save_bond(Some(bond));
                why!("phone.bonded", stored);
                log::info!(target: "phone", "VANA_PHONE bonded stored={stored}");
            }
            Some(Change::Forgotten) => {
                let stored = shell.save_bond(None);
                why!("phone.forgotten", stored);
                log::info!(target: "phone", "VANA_PHONE forgotten stored={stored}");
            }
            None => {}
        }
        self.phone
            .bonding
            .follow(shell.settings.bond, shell.settings_source);
    }
}

#[cfg(test)]
impl Runtime {
    /// The shell's settings hold this bond, as after a save step.
    pub(in crate::app) fn hold_bond(&mut self, bond: Option<Bond>) {
        self.phone.bonding.follow(bond, Source::Current);
    }
}
