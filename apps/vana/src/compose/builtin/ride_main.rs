//! The Stats ride page: the top line, on a course the chip under it, then an
//! even grid of two columns and four rows, power and heart rate filled with
//! their zones on top. The radar strip, while one is paired, takes its room
//! at the left and the grid shares what is left.
use super::{Builtin, Nodes};
use crate::compose::input::{Action, Button, Buttons, Go};
use crate::compose::kit::field::Field;
use crate::compose::kit::{field, grid, rule};
use crate::compose::node::{Flags, Node, Size, When};
use crate::compose::registry::{CHIP, SPACE, TOP_LINE};
use device_api::input::Role;

pub const BUILTIN: &Builtin = &Builtin {
    tree: || tree(),
    buttons: Buttons {
        act: Some(Button {
            action: Action::Ride(Role::Act),
            cue: None,
        }),
        back: Some(Button {
            action: Action::Ride(Role::Back),
            cue: None,
        }),
        move_: Some(Button {
            action: Action::Go(Go::Next),
            cue: None,
        }),
        held: None,
    },
};

/// Gliding tiles a page shows at most.
pub const GLIDES: usize = 4;
const RADAR_UNITS: u8 = crate::screens::ride::RADAR_WIDTH as u8;
/// The chip's room from the panel's left edge.
const CHIP_INSET: u8 = 8;

const CELLS: [[Field; 2]; 4] = [
    [Field::Pwr, Field::Heart],
    [Field::Spd, Field::Cad],
    [Field::Grade, Field::Climb],
    [Field::Dist, Field::Np],
];

pub fn tree() -> Nodes {
    let grow = Size::grow(1);
    let radar = When::new(Flags::RADAR, Flags::NONE);
    let course = When::new(Flags::COURSE, Flags::NONE);
    let rows = CELLS.map(|row| row.map(field));
    [
        Node::col(4, grow),
        Node::leaf(TOP_LINE, 0, Size::CONTENT),
        Node::row(2, Size::CONTENT).when(course),
        Node::leaf(SPACE, 0, Size::units(CHIP_INSET)),
        Node::leaf(CHIP, 0, grow),
        rule(),
        Node::row(2, grow),
        Node::leaf(SPACE, 0, Size::units(RADAR_UNITS)).when(radar),
    ]
    .into_iter()
    .chain(grid(&rows, grow))
    .collect()
}
