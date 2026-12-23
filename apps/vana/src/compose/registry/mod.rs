//! Every tile kind, by the id a tree stores. Ids come in one block per
//! family, each family in a file of its own, so adding a tile touches only
//! its family's file.
use super::tile::Component;

mod kit;
mod map_summary;
mod phone;
mod primitive;
mod profile;
mod ride;
mod rides;
mod road;
mod routes;
mod script;
mod segment;
mod sensors;
mod sheet;
mod statics;

#[allow(unused_imports)]
pub use {
    kit::*, map_summary::*, phone::*, primitive::*, profile::*, ride::*, rides::*, road::*,
    routes::*, script::*, segment::*, sensors::*, sheet::*, statics::*,
};

/// A family's block of ids and its tiles, the first at the block's start.
struct Family {
    first: u8,
    end: u8,
    tiles: &'static [&'static dyn Component],
}

const fn family(first: u8, end: u8, tiles: &'static [&'static dyn Component]) -> Family {
    Family { first, end, tiles }
}

/// One line a family, in id order.
const FAMILIES: &[Family] = &[
    family(0, 15, primitive::TILES),
    #[cfg(test)]
    family(
        TAP,
        TAP + 1,
        &[&super::tile::Erased::<super::input::tests::Tap>::NEW],
    ),
    family(16, 32, ride::TILES),
    family(road::ROAD_FIELD, 36, road::TILES),
    family(profile::LINK, 40, profile::TILES),
    family(40, rides::RIDES_HEAD, map_summary::TILES),
    family(rides::RIDES_HEAD, 48, rides::TILES),
    family(48, 56, statics::TILES),
    family(statics::LINE, 64, statics::QUESTIONS),
    family(phone::DIGITS, routes::ROUTES_HEAD, phone::TILES),
    family(routes::ROUTES_HEAD, 80, routes::TILES),
    family(80, segment::SEGMENT_MARK, script::TILES),
    family(segment::SEGMENT_MARK, 96, segment::TILES),
    family(96, 104, sensors::TILES),
    family(104, 112, sheet::TILES),
    family(kit::FIELD, 124, kit::TILES),
];

const _: () = {
    let mut at = 0;
    while at < FAMILIES.len() {
        let family = &FAMILIES[at];
        assert!(family.tiles.len() <= (family.end - family.first) as usize);
        assert!(at == 0 || FAMILIES[at - 1].end <= family.first);
        at += 1;
    }
};

/// Kept for the input tests' tile, past the primitives.
#[cfg(test)]
pub const TAP: u8 = 15;

/// The tile kind `id` names, if there is one.
pub fn get(id: u8) -> Option<&'static dyn Component> {
    let family = FAMILIES
        .iter()
        .find(|family| (family.first..family.end).contains(&id))?;
    family.tiles.get(usize::from(id - family.first)).copied()
}

/// The tile kind of an id a parsed tree holds.
pub fn tile(id: u8) -> &'static dyn Component {
    match get(id) {
        Some(tile) => tile,
        None => unreachable!("parse admits only known kinds"),
    }
}

/// Every tile kind with its id.
pub fn every() -> impl Iterator<Item = (u8, &'static dyn Component)> {
    FAMILIES
        .iter()
        .flat_map(|family| (family.first..).zip(family.tiles.iter().copied()))
}
