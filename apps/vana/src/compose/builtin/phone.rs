use super::{Builtin, Nodes};
use crate::compose::input::{Action, Button, Buttons, OnPage};
use crate::compose::kit::facts::Card;
use crate::compose::kit::item::Button as Item;
use crate::compose::kit::space;
use crate::compose::kit::symbol::Mark;
use crate::compose::kit::text::Say;
use crate::compose::node::{Node, Size};
use crate::compose::registry::{self, FACTS, ITEM, SPACE, SYMBOL, TEXT};
use crate::screens::cue::Icon;
use crate::screens::theme::LAYOUT;

const fn page(act: OnPage, cue: Option<Icon>) -> Option<Button> {
    Some(Button {
        action: Action::Page(act),
        cue,
    })
}

pub const WINDOW: &Builtin = &Builtin {
    tree: || {
        let gap = LAYOUT.space.gap;
        let (content, grow) = (Size::CONTENT, Size::grow(1));
        [
            Node::col(7, grow),
            Node::leaf(SPACE, 0, grow),
            Node::leaf(SYMBOL, Mark::Phone as u8, content),
            space(gap),
            Node::leaf(TEXT, Say::OpenVana as u8, content),
            space(gap),
            Node::leaf(TEXT, Say::HoldClose as u8, content),
            Node::leaf(SPACE, 0, grow),
        ]
        .into_iter()
        .collect()
    },
    buttons: Buttons {
        act: None,
        back: page(OnPage::Back, None),
        move_: None,
        held: None,
    },
};

pub const DIGITS: &Builtin = &Builtin {
    tree: || {
        let gap = LAYOUT.space.gap;
        let (content, grow) = (Size::CONTENT, Size::grow(1));
        [
            Node::col(5, grow),
            Node::leaf(SPACE, 0, grow),
            Node::leaf(registry::DIGITS, 0, content),
            space(gap + gap),
            Node::leaf(TEXT, Say::ConfirmOnIphone as u8, content),
            Node::leaf(SPACE, 0, grow),
        ]
        .into_iter()
        .collect()
    },
    buttons: Buttons {
        act: None,
        back: None,
        move_: None,
        held: None,
    },
};

pub const DONE: &Builtin = &Builtin {
    tree: || {
        let gap = LAYOUT.space.gap;
        let (content, grow) = (Size::CONTENT, Size::grow(1));
        [
            Node::col(5, grow),
            Node::leaf(SPACE, 0, grow),
            Node::leaf(SYMBOL, Mark::PhonePaired as u8, content),
            space(gap),
            Node::leaf(TEXT, Say::PhonePaired as u8, content),
            Node::leaf(SPACE, 0, grow),
        ]
        .into_iter()
        .collect()
    },
    buttons: Buttons {
        act: page(OnPage::Back, None),
        back: page(OnPage::Back, None),
        move_: page(OnPage::Back, None),
        held: None,
    },
};

pub const PAIRED: &Builtin = &Builtin {
    tree: || {
        let space = &LAYOUT.space;
        let content = Size::CONTENT;
        let lines = [
            Node::leaf(SYMBOL, Mark::Phone as u8, content),
            self::space(space.gap),
            Node::leaf(TEXT, Say::PhonePaired as u8, content),
            self::space(space.pad + space.gap),
            Node::row(3, content),
            self::space(space.pad),
            Node::leaf(FACTS, Card::Phone as u8, Size::grow(1)),
            self::space(space.pad),
        ];
        stop_screen(&lines, 5, &[Item::Forget])
    },
    buttons: Buttons {
        act: page(OnPage::Forget, Some(Icon::Trash)),
        back: page(OnPage::Back, None),
        move_: None,
        held: None,
    },
};

pub const FORGET: &Builtin = &Builtin {
    tree: || {
        let space = &LAYOUT.space;
        let content = Size::CONTENT;
        let lines = [
            Node::leaf(SYMBOL, Mark::ForgetPhone as u8, content),
            self::space(space.gap),
            Node::leaf(TEXT, Say::ForgetPhone as u8, content),
            self::space(space.gap),
            Node::leaf(TEXT, Say::StopsConnecting as u8, content),
            self::space(space.gap),
            Node::leaf(TEXT, Say::AlsoForgetVana as u8, content),
            Node::leaf(TEXT, Say::InIosSettings as u8, content),
        ];
        stop_screen(&lines, 8, &[Item::Keep, Item::ForgetNow])
    },
    buttons: Buttons {
        act: page(OnPage::Answer(true), Some(Icon::Trash)),
        back: page(OnPage::Back, None),
        move_: page(OnPage::Back, Some(Icon::Back)),
        held: None,
    },
};

fn stop_screen(lines: &[Node], children: u8, buttons: &[Item]) -> Nodes {
    let gap = LAYOUT.space.gap;
    let row = [
        Node::leaf(SPACE, 0, Size::grow(1)),
        Node::row(2 * buttons.len() as u8 + 1, Size::CONTENT),
        space(gap),
    ];
    let items = buttons
        .iter()
        .flat_map(|item| [Node::leaf(ITEM, *item as u8, Size::grow(1)), space(gap)]);
    [
        Node::col(children + 4, Size::grow(1)),
        space(LAYOUT.space.lead),
    ]
    .into_iter()
    .chain(lines.iter().copied())
    .chain(row)
    .chain(items)
    .chain([space(gap)])
    .collect()
}
