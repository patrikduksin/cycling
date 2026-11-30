//! VANA's drawing primitives: the canvas, the palette and themes, panel
//! scaling, the chrome, icons, key cues and the panels VANA lays out for.
#![no_std]

#[cfg(all(feature = "invariants", target_os = "none"))]
compile_error!("invariants checks run in the simulator and never reach a device");

#[cfg(any(test, feature = "invariants"))]
extern crate std;

pub mod brand;
pub mod canvas;
pub mod chrome;
pub mod cue;
pub mod icons;
/// The panels firmware and tests lay out for, from every device and test
/// model manifest (build.rs).
pub mod limits {
    include!(concat!(env!("OUT_DIR"), "/limits.rs"));
}
pub mod look;
pub mod scaled;
pub mod text;
pub mod theme;

use device_api::input::Fixtures;

const _: () = assert!(
    limits::HEIGHT <= firmware_shell::shell::MAX_HEIGHT,
    "the shell keys fewer bands than the tallest panel has"
);

#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Device {
    pub scaled: scaled::Scaled,
    pub keys: cue::Keys,
}

impl Device {
    /// Panics, at compile time in a const, when a role has no key or two
    /// keys' tabs would overlap.
    pub const fn of(scaled: scaled::Scaled, buttons: &Fixtures) -> Self {
        let keys = cue::Keys::of(buttons);
        keys.assert_apart(&scaled);
        Self { scaled, keys }
    }
}

/// The C606: a 240 × 320 panel at scale 1.
pub static C606: Device = Device::of(scaled::BASE, &limits::C606_BUTTONS);

#[cfg(any(test, feature = "testing"))]
pub mod panels {
    use super::{Device, limits::C606_BUTTONS, scaled::Scaled};

    pub static WIDE: Device = Device::of(Scaled::of(240, 400), &C606_BUTTONS);
    pub static SMALL: Device = Device::of(Scaled::of(180, 240), &C606_BUTTONS);
    pub static ALL: [&Device; 3] = [&super::C606, &WIDE, &SMALL];
}
