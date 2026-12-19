//! ROUTES: the courses kept, up to five. MOVE walks them and ACT opens the
//! focused one; BACK is Home. A route shows its outline, distance, climb
//! and the way to its start, and ACT rides it.
use super::{Builtin, Nodes};
use crate::compose::input::{Action, Button, Buttons, ListAct, OnPage};
use crate::compose::node::{Node, Size};
use crate::compose::registry::{ROUTE_FACTS, ROUTE_MAP, ROUTE_ROW, ROUTES_HEAD, SPACE};
use crate::screens::routes::ROWS;
use vana_draw::cue::Icon;

const SIDE: u8 = 4;
const LEAD: u8 = 10;
const GAP: u8 = 6;
const BETWEEN: u8 = 4;
/// Under the outline, clear of the corner cues.
const FOOT: u8 = 46;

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

/// One route: ACT rides it.
pub const DETAIL: &Builtin = &Builtin {
    tree: detail,
    buttons: Buttons {
        act: button(Action::Page(OnPage::Answer(true)), Some(Icon::Play)),
        back: BACK,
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
        Node::leaf(ROUTES_HEAD, 0, content),
        space(units(GAP)),
    ]);
    for row in 0..ROWS as u8 {
        if row > 0 {
            let _ = column.push(space(units(BETWEEN)));
        }
        let _ = column.push(Node::leaf(ROUTE_ROW, row, content));
    }
    let _ = column.push(space(Size::grow(1)));
    page(&column)
}

fn detail() -> Nodes {
    let units = Size::units;
    page(&[
        Node::col(5, Size::grow(1)),
        space(units(LEAD)),
        Node::leaf(ROUTE_FACTS, 0, Size::CONTENT),
        space(units(GAP)),
        Node::leaf(ROUTE_MAP, 0, Size::grow(1)),
        space(units(FOOT)),
    ])
}
