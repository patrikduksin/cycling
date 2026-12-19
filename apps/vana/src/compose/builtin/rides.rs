//! RIDES: the kept rides newest first. MOVE walks them and ACT opens the
//! focused one; BACK is Home. A ride shows its numbers, and ACT asks
//! DELETE RIDE?, which ACT answers and BACK keeps. A ride the phone has not
//! confirmed has no ACT.
use super::{Builtin, Nodes};
use crate::compose::input::{Action, Button, Buttons, ListAct, OnPage};
use crate::compose::kit::text::Say;
use crate::compose::node::{Node, Size};
use crate::compose::registry::{RIDE_FACTS, RIDE_ROW, RIDES_HEAD, SPACE, TEXT};
use crate::screens::rides::ROWS;
use vana_draw::cue::Icon;
use vana_draw::theme::LAYOUT;

const SIDE: u8 = 4;
const LEAD: u8 = 10;
const GAP: u8 = 6;
const BETWEEN: u8 = 4;

const fn button(action: Action, cue: Option<Icon>) -> Option<Button> {
    Some(Button { action, cue })
}

const BACK: Option<Button> = button(Action::Page(OnPage::Back), None);

pub const LIST: &Builtin = &Builtin {
    tree: list,
    buttons: Buttons {
        act: button(Action::List(ListAct::Act), Some(Icon::Open)),
        back: BACK,
        move_: button(Action::List(ListAct::Step), Some(Icon::Step)),
        held: None,
    },
};

pub const DETAIL: &Builtin = &Builtin {
    tree: detail,
    buttons: Buttons {
        act: button(Action::Page(OnPage::Forget), Some(Icon::Trash)),
        back: BACK,
        move_: None,
        held: None,
    },
};

/// A ride the phone has not confirmed: it only shows.
pub const UNSAVED: &Builtin = &Builtin {
    tree: detail,
    buttons: Buttons {
        act: None,
        back: BACK,
        move_: None,
        held: None,
    },
};

pub const DELETE: &Builtin = &Builtin {
    tree: || {
        let content = Size::CONTENT;
        let gap = LAYOUT.space.gap;
        [
            Node::col(7, Size::grow(1)),
            space(Size::grow(1)),
            Node::leaf(TEXT, Say::DeleteRide as u8, content),
            space(Size::units(gap)),
            Node::leaf(TEXT, Say::HidesIt as u8, content),
            Node::leaf(TEXT, Say::FromPhone as u8, content),
            space(Size::grow(1)),
            space(Size::units(LAYOUT.space.lead)),
        ]
        .into_iter()
        .collect()
    },
    buttons: Buttons {
        act: button(Action::Page(OnPage::Answer(true)), Some(Icon::Trash)),
        back: button(Action::Page(OnPage::Answer(false)), Some(Icon::Back)),
        move_: None,
        held: None,
    },
};

const fn space(size: Size) -> Node {
    Node::leaf(SPACE, 0, size)
}

/// The page's column between its sides.
fn page(column: &[Node]) -> Nodes {
    let units = Size::units;
    [Node::row(3, Size::grow(1)), space(units(SIDE))]
        .into_iter()
        .chain(column.iter().copied())
        .chain([space(units(SIDE))])
        .collect()
}

fn list() -> Nodes {
    let (units, content) = (Size::units, Size::CONTENT);
    let mut column: heapless::Vec<Node, 16> = heapless::Vec::new();
    let _ = column.extend_from_slice(&[
        Node::col(3 + 2 * ROWS as u8, Size::grow(1)),
        space(units(LEAD)),
        Node::leaf(RIDES_HEAD, 0, content),
        space(units(GAP)),
    ]);
    for row in 0..ROWS as u8 {
        if row > 0 {
            let _ = column.push(space(units(BETWEEN)));
        }
        let _ = column.push(Node::leaf(RIDE_ROW, row, content));
    }
    let _ = column.push(space(Size::grow(1)));
    page(&column)
}

fn detail() -> Nodes {
    page(&[
        Node::col(3, Size::grow(1)),
        space(Size::units(LEAD)),
        Node::leaf(RIDE_FACTS, 0, Size::CONTENT),
        space(Size::grow(1)),
    ])
}
