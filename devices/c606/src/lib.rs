#![no_std]
#![deny(clippy::undocumented_unsafe_blocks)]
#[cfg(test)]
extern crate std;
#[cfg(feature = "hardware")]
extern crate alloc;
#[cfg(any(feature = "hardware", test))]
pub mod activity;
#[cfg(feature = "hardware")]
pub mod board;
#[cfg(feature = "hardware")]
pub mod capabilities;
#[cfg(any(feature = "hardware", test))]
pub mod cores;
pub mod drivers;
/// What this device is fitted with, from its `device.toml` (build.rs).
pub mod fitted {
    include!(concat!(env!("OUT_DIR"), "/fitted.rs"));
}
#[cfg(any(feature = "scripted-gnss", test))]
mod scripted;
#[cfg(feature = "hardware")]
pub mod stack;
