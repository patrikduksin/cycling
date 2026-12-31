#![no_std]

#[cfg(all(feature = "invariants", target_os = "none"))]
compile_error!("invariants checks run in the simulator and never reach a device");

#[cfg(any(test, feature = "invariants"))]
extern crate std;

#[macro_use]
extern crate vana_domain;

pub mod app;
pub mod clock;
pub mod compose;
pub mod screens;
#[cfg(test)]
mod testing;
