use crate::compose::kit::digits;
use crate::compose::tile::{Component, Erased};

pub const DIGITS: u8 = 64;

pub(super) static TILES: &[&dyn Component] = &[&Erased::<digits::DigitsTile>::NEW];
