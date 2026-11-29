//! Pairing with the VANA iPhone app. Over USB, `PHONE PAIR` makes a fresh
//! 32-byte key and a 4-byte id from hardware entropy and replies
//! `vanaride://pair?id=<hex8>&k=<base64url key>`, which the phone opens from
//! its camera and keeps. The shell saves the pairing with its settings, in
//! place of the one before, so the phone before stops working: one phone at
//! a time. While a pairing is saved VANA serves the phone's Bluetooth
//! requests, through rides too; without one the device never advertises.
use super::Runtime;
use core::fmt::Write;
use device_api::server::{AccessPoint, Bond, Phone, Pairing};
use firmware_services::why;
use firmware_shell::shell::Shell;

const SEED: usize = 36;
const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// The saved pairing, and the entropy and new pairing `PHONE PAIR` uses.
#[derive(Default)]
pub(super) struct Pairings {
    saved: Option<Pairing>,
    fresh: Option<Pairing>,
    forget: bool,
    /// The bonded phone's keys the shell holds, and a new bond the device
    /// made, until the shell saved it.
    bond: Option<Bond>,
    fresh_bond: Option<Bond>,
    /// Hardware entropy for the next pairing, drawn on a service step since
    /// a command has no entropy source of its own.
    seed: Option<[u8; SEED]>,
}

impl Pairings {
    pub(super) fn saved(&self) -> Option<Pairing> {
        self.saved
    }

    pub(super) fn take_new(&mut self) -> Option<Pairing> {
        let seed = self.seed.take()?;
        let mut pairing = Pairing {
            id: [0; 4],
            key: [0; 32],
        };
        pairing.id.copy_from_slice(&seed[..4]);
        pairing.key.copy_from_slice(&seed[4..]);
        Some(pairing)
    }

    pub(super) fn save(&mut self, pairing: Pairing) {
        self.fresh = Some(pairing);
        self.forget = false;
    }

    pub(super) fn forget(&mut self) {
        self.fresh = None;
        self.forget = true;
    }

    fn standing(&self) -> Option<Pairing> {
        match (self.fresh, self.forget) {
            (Some(fresh), _) => Some(fresh),
            (None, true) => None,
            (None, false) => self.saved,
        }
    }
}

fn write_id(out: &mut impl Write, id: [u8; 4]) -> core::fmt::Result {
    id.iter().try_for_each(|byte| write!(out, "{byte:02x}"))
}

/// The pairing's URL, as the phone's camera opens it.
pub fn url(pairing: &Pairing) -> heapless::String<80> {
    let mut url = heapless::String::new();
    let _ = url.push_str("vanaride://pair?id=");
    let _ = write_id(&mut url, pairing.id);
    let _ = url.push_str("&k=");
    let mut bits = 0u32;
    let mut held = 0;
    for byte in pairing.key {
        bits = bits << 8 | u32::from(byte);
        held += 8;
        while held >= 6 {
            held -= 6;
            let _ = url.push(char::from(BASE64URL[(bits >> held) as usize & 63]));
        }
    }
    if held > 0 {
        let _ = url.push(char::from(BASE64URL[(bits << (6 - held)) as usize & 63]));
    }
    url
}

impl Runtime {
    /// Keep entropy for the next `PHONE PAIR` at hand.
    pub(super) fn draw_seed(&mut self, ap: &mut impl AccessPoint) {
        if self.phone.pairing.seed.is_some() {
            return;
        }
        let mut seed = [0; SEED];
        for word in seed.chunks_mut(4) {
            word.copy_from_slice(&ap.entropy().to_le_bytes());
        }
        self.phone.pairing.seed = Some(seed);
    }

    /// The pairing the phone's link is sealed with: the Phone page's code's
    /// while it is up, else the saved one. The device hands it to its
    /// transport every pass; none keeps the device from advertising.
    pub fn sealing(&self) -> Option<Pairing> {
        self.phone
            .page
            .pending()
            .or_else(|| self.phone.pairing.standing())
    }

    /// What the device's phone transport follows: the bond the shell holds
    /// (or the new one until it is saved), and the pairing window, open
    /// while there is no bond or the Phone page shows its code to pair a
    /// new phone.
    pub fn phone(&self) -> Phone {
        let pairing = &self.phone.pairing;
        let bond = match (pairing.fresh_bond, pairing.forget) {
            (Some(fresh), _) => Some(fresh),
            (None, true) => None,
            (None, false) => pairing.bond,
        };
        Phone {
            bond,
            pairable: bond.is_none() || self.phone.page.pending().is_some(),
        }
    }

    /// The device made a new bond with a phone: save it on the next pass,
    /// in place of the one before.
    pub fn bonded(&mut self, bond: Bond) {
        if self.phone().bond != Some(bond) {
            self.phone.pairing.fresh_bond = Some(bond);
            self.phone.pairing.forget = false;
        }
    }

    /// `PHONE PAIR`: a new pairing, saved on the next pass, and its URL.
    pub(in crate::app) fn pair_command(&mut self, output: &mut impl Write) -> &'static str {
        let Some(pairing) = self.phone.pairing.take_new() else {
            return "BUSY";
        };
        self.phone.pairing.save(pairing);
        write_pairing(&pairing, output)
    }

    /// What `PHONE` reports of the pairing: the code's id while the Phone
    /// page shows one, then the saved id, `pending` while a new one waits for
    /// its save, or `none`; then the paired phone's Bluetooth link.
    pub(in crate::app) fn write_paired(&self, output: &mut impl Write) -> core::fmt::Result {
        if let Some(code) = self.phone.page.pending() {
            write!(output, " code=")?;
            write_id(output, code.id)?;
        }
        match (self.phone.pairing.fresh, self.phone.pairing.saved) {
            (Some(_), _) => write!(output, " paired=pending")?,
            (None, Some(saved)) => {
                write!(output, " paired=")?;
                write_id(output, saved.id)?;
            }
            (None, None) => write!(output, " paired=none")?,
        }
        write!(output, " link={}", self.phone.link.name())
    }

    /// Save a new pairing through the shell, once, and follow the pairing
    /// the shell holds.
    #[inline(never)]
    pub(in crate::app) fn save_pairing<D, I, P, B>(&mut self, shell: &mut Shell<D, I, P, B>)
    where
        D: device_api::display::Display,
        I: device_api::input::InputSource,
        P: device_api::power::Power,
        B: device_api::storage::OwnedFlash,
    {
        if let Some(fresh) = self.phone.pairing.fresh.take() {
            let saved = shell.save_pairing(Some(fresh));
            why!("phone.paired", saved);
            log::info!(target: "phone", "VANA_PHONE paired saved={saved}");
        }
        if let Some(fresh) = self.phone.pairing.fresh_bond.take() {
            let saved = shell.save_bond(Some(fresh));
            why!("phone.bonded", saved);
            log::info!(target: "phone", "VANA_PHONE bonded saved={saved}");
        }
        if core::mem::take(&mut self.phone.pairing.forget) {
            let saved = shell.save_pairing(None) & shell.save_bond(None);
            why!("phone.forgotten", saved);
            log::info!(target: "phone", "VANA_PHONE forgotten saved={saved}");
        }
        self.phone.pairing.saved = shell.settings.pairing;
        self.phone.pairing.bond = shell.settings.bond;
        shell.hold_full_light(self.phone.page.full_light());
    }

    /// Use the pairing the shell holds.
    #[cfg(test)]
    pub(in crate::app) fn follow_pairing(&mut self, pairing: Option<Pairing>) {
        self.phone.pairing.saved = pairing;
    }
}

/// `id=<hex8> url=<the pairing's URL>`, as `PHONE PAIR` and `PHONE CODE`
/// reply.
pub(super) fn write_pairing(pairing: &Pairing, output: &mut impl Write) -> &'static str {
    let written = write!(output, "id=")
        .and_then(|()| write_id(output, pairing.id))
        .and_then(|()| write!(output, " url={}", url(pairing)));
    if written.is_err() {
        return "OUTPUT";
    }
    "ACCEPTED"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_carries_the_id_in_hex_and_the_key_in_unpadded_base64url() {
        let mut key = [0; 32];
        for (index, byte) in key.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_mul(37) ^ 0xfb;
        }
        let url = url(&Pairing {
            id: [0x0a, 0xbc, 0x00, 0xff],
            key,
        });
        assert_eq!(
            url.as_str(),
            "vanaride://pair?id=0abc00ff&k=-96xlG9CJfjTtolsRxr90KuOYUQf8tWog2Y5HPfKrYA"
        );
        assert_eq!(url.len(), 30 + 43);
    }
}
