//! What a firmware build derives from the tree: the device manifests
//! (`devices/<name>/device.toml`), the Rust tables build scripts generate from
//! them, and the content hash that names a build.

use std::fmt;

macro_rules! refuse {
    ($($arg:tt)*) => {
        return Err($crate::Error(format!($($arg)*)))
    };
}

mod generate;
mod hash;
mod manifest;
mod value;

pub use generate::{fitted_rs, limits_rs, models_rs};
pub use hash::{Build, Scope, main_checkout, name_build, toolchain};
pub use manifest::{
    Architecture, Device, Fixture, Model, Owned, Partition, devices, models, parse, parse_rules,
    parse_test_model, select,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error(error.to_string())
    }
}
