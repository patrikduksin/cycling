//! Ids 72–75: the ROUTES page's tiles.
use crate::compose::tile::{Component, Erased};
use crate::compose::tiles::routes;

pub const ROUTES_HEAD: u8 = 72;
pub const ROUTE_ROW: u8 = 73;
pub const ROUTE_FACTS: u8 = 74;
pub const ROUTE_MAP: u8 = 75;

pub(super) static TILES: &[&dyn Component] = &[
    &Erased::<routes::Head>::NEW,
    &Erased::<routes::Row>::NEW,
    &Erased::<routes::Route>::NEW,
    &Erased::<routes::Map>::NEW,
];

const _: () = assert!(TILES.len() == (ROUTE_MAP - ROUTES_HEAD) as usize + 1);
