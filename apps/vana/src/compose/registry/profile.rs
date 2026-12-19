//! Ids 36–39: Home's links to the rider's pages, and the PROFILE page.
use crate::compose::tile::{Component, Erased};
use crate::compose::tiles::{home, profile};

pub const LINK: u8 = 36;
pub const PROFILE_FIELD: u8 = 37;
pub const PROFILE_ZONES: u8 = 38;

pub(super) static TILES: &[&dyn Component] = &[
    &Erased::<home::Link>::NEW,
    &Erased::<profile::FieldRow>::NEW,
    &Erased::<profile::Zones>::NEW,
];

const _: () = assert!(TILES.len() == (PROFILE_ZONES - LINK) as usize + 1);
