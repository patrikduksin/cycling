//! Ids 44–47: the RIDES page's tiles.
use crate::compose::tile::{Component, Erased};
use crate::compose::tiles::rides;

pub const RIDES_HEAD: u8 = 44;
pub const RIDE_ROW: u8 = 45;
pub const RIDE_FACTS: u8 = 46;

pub(super) static TILES: &[&dyn Component] = &[
    &Erased::<rides::Head>::NEW,
    &Erased::<rides::Row>::NEW,
    &Erased::<rides::Ride>::NEW,
];

const _: () = assert!(TILES.len() == (RIDE_FACTS - RIDES_HEAD) as usize + 1);
