//! Ids 88–95: the live segment's tiles, its offer and its ride page.
use crate::compose::tile::{Component, Erased};
use crate::compose::tiles::segment;

pub const SEGMENT_MARK: u8 = 88;
pub const SEGMENT_LINE: u8 = 89;
pub const SEGMENT_TIME: u8 = 90;
pub const SEGMENT_FACTS: u8 = 91;
pub const SEGMENT_PROFILE: u8 = 92;
pub const SEGMENT_CHOICE: u8 = 93;

pub(super) static TILES: &[&dyn Component] = &[
    &Erased::<segment::Mark>::NEW,
    &Erased::<segment::Line>::NEW,
    &Erased::<segment::Time>::NEW,
    &Erased::<segment::Facts>::NEW,
    &Erased::<segment::Profile>::NEW,
    &Erased::<segment::Choice>::NEW,
];

const _: () = assert!(TILES.len() == (SEGMENT_CHOICE - SEGMENT_MARK) as usize + 1);
