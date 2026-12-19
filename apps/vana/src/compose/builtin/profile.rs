//! PROFILE: the rider's age, weight and FTP over the power zones they give.
//! MOVE walks the fields and ACT edits the focused one; while it edits, ACT
//! steps it up, MOVE down and BACK is done. ACT on PHONE opens the phone
//! page.
use super::{Builtin, Nodes};
use crate::compose::input::{Action, Button, Buttons, OnPage};
use crate::compose::kit::text::Say;
use crate::compose::node::{Node, Size};
use crate::compose::registry::{PROFILE_FIELD, PROFILE_ZONES, SPACE, TEXT};
use crate::compose::tile::Arg;
use crate::compose::tiles::profile::Row;
use crate::screens::profile::Field;
use vana_draw::cue::Icon;

const SIDE: u8 = 4;
const LEAD: u8 = 6;
const GAP: u8 = 6;
const BETWEEN: u8 = 4;

const fn page(act: OnPage, cue: Option<Icon>) -> Option<Button> {
    Some(Button {
        action: Action::Page(act),
        cue,
    })
}

pub const VIEW: &Builtin = &Builtin {
    tree: || tree(true),
    buttons: Buttons {
        act: None,
        back: page(OnPage::Back, None),
        move_: None,
        held: None,
    },
};

pub const EDIT: &Builtin = &Builtin {
    tree: || tree(false),
    buttons: Buttons {
        act: page(OnPage::More, Some(Icon::More)),
        back: page(OnPage::Back, None),
        move_: page(OnPage::Less, Some(Icon::Less)),
        held: None,
    },
};

const fn space(size: Size) -> Node {
    Node::leaf(SPACE, 0, size)
}

fn tree(edits: bool) -> Nodes {
    let (units, content) = (Size::units, Size::CONTENT);
    let field = |field: Field| Node::leaf(PROFILE_FIELD, Row { field, edits }.encode(), content);
    [
        Node::row(3, Size::grow(1)),
        space(units(SIDE)),
        Node::col(13, Size::grow(1)),
        space(units(LEAD)),
        Node::leaf(TEXT, Say::Profile as u8, content),
        space(units(GAP)),
        field(Field::Age),
        space(units(BETWEEN)),
        field(Field::Weight),
        space(units(BETWEEN)),
        field(Field::Ftp),
        space(units(BETWEEN)),
        field(Field::Phone),
        space(units(GAP)),
        Node::leaf(PROFILE_ZONES, 0, content),
        space(Size::grow(1)),
        space(units(SIDE)),
    ]
    .into_iter()
    .collect()
}
