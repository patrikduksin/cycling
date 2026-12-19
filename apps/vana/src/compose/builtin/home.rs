//! Home, a watch face that starts the ride: one big Ride button, or with a
//! workout planned for today its card over "Just ride" (`TODAY`), and
//! links to PROFILE, RIDES and ROUTES after the start.
use super::{Builtin, Nodes};
use crate::compose::input::{Action, Button, Buttons, Go};
use crate::compose::node::{Node, Size};
use crate::compose::registry::{FACE, LINK, SPACE, START, TODAY as TODAY_CARD, WIDGET};
use crate::compose::tiles::home::{
    Begin, FACE_UNITS, JUST_RIDE_UNITS, LINK_UNITS, LinkTo, Opens, RIDE_UNITS, TODAY_UNITS,
    WIDGET_UNITS,
};

const BUTTONS: Buttons = Buttons {
    act: None,
    back: Some(Button {
        action: Action::Go(Go::TurnOff),
        cue: None,
    }),
    move_: None,
    held: None,
};

pub const BUILTIN: &Builtin = &Builtin {
    tree: || {
        let units = Size::units;
        let [row, profile, gap, rides, gap_2, routes] = links(units(LINK_UNITS));
        home(&[
            Node::col(5, Size::grow(1)),
            space(Size::grow(1)),
            Node::leaf(START, Begin::Ride as u8, units(RIDE_UNITS)),
            space(units(BETWEEN)),
            row,
            profile,
            gap,
            rides,
            gap_2,
            routes,
            space(units(FOOT)),
        ])
    },
    buttons: BUTTONS,
};

/// Home with a workout planned for today. No row is left under "Just
/// ride", so the links stack beside it, without the shapes for their pills.
pub const TODAY: &Builtin = &Builtin {
    tree: || {
        let units = Size::units;
        home(&[
            Node::col(5, Size::grow(1)),
            space(Size::grow(1)),
            Node::leaf(TODAY_CARD, 0, units(TODAY_UNITS)),
            space(units(BETWEEN)),
            Node::row(3, units(JUST_RIDE_UNITS)),
            Node::leaf(START, Begin::JustRide as u8, Size::grow(1)),
            space(units(BETWEEN)),
            Node::col(3, Size::CONTENT),
            Node::leaf(LINK, link(Opens::Profile, true), Size::CONTENT),
            Node::leaf(LINK, link(Opens::Rides, true), Size::CONTENT),
            Node::leaf(LINK, link(Opens::Routes, true), Size::CONTENT),
            space(units(FOOT)),
        ])
    },
    buttons: BUTTONS,
};

/// The row of links to the rider's pages under Ride, each an equal share.
const fn links(size: Size) -> [Node; 6] {
    [
        Node::row(5, size),
        Node::leaf(LINK, link(Opens::Profile, false), Size::grow(1)),
        space(Size::units(BETWEEN)),
        Node::leaf(LINK, link(Opens::Rides, false), Size::grow(1)),
        space(Size::units(BETWEEN)),
        Node::leaf(LINK, link(Opens::Routes, false), Size::grow(1)),
    ]
}

const fn link(opens: Opens, plain: bool) -> u8 {
    opens as u8 | if plain { LinkTo::PLAIN } else { 0 }
}

const WIDGET_TOP: u8 = 12;
const WIDGET_LEFT: u8 = 12;
const BETWEEN: u8 = 7;
const SIDE: u8 = 8;
const FOOT: u8 = 10;

const fn space(size: Size) -> Node {
    Node::leaf(SPACE, 0, size)
}

/// The face and the status widget over `start`, a column of the ways to
/// start a ride.
fn home(start: &[Node]) -> Nodes {
    let units = Size::units;
    [
        Node::col(4, Size::grow(1)),
        Node::leaf(FACE, 0, units(FACE_UNITS)),
        space(units(WIDGET_TOP)),
        Node::row(3, units(WIDGET_UNITS)),
        space(units(WIDGET_LEFT)),
        Node::leaf(WIDGET, 0, Size::CONTENT),
        space(Size::grow(1)),
        Node::row(3, Size::grow(1)),
        space(units(SIDE)),
    ]
    .into_iter()
    .chain(start.iter().copied())
    .chain([space(units(SIDE))])
    .collect()
}
