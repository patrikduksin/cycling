//! The live segment's screens. Its offer, phone style over the ride page:
//! the flag on a blue disc, the segment's name and "Segment ahead", its
//! distance and PR as a card, and DISCARD over MOVE and START over ACT. ACT
//! starts the attempt; MOVE or BACK discards the segment for the ride; left
//! alone it goes once the rider passes the start. And the attempt's ride
//! page, which opens as it starts and MOVE pages away from and back to: the
//! name and how far along, the time and how it stands against the PR, the
//! PR, distance to go and grade, and the segment's profile with the rider
//! on it.
use super::{Builtin, Nodes};
use crate::compose::input::{Action, Button, Buttons, Go, OnPage};
use crate::compose::kit::rule;
use crate::compose::node::{Flags, Node, Size, When};
use crate::compose::registry::{
    SEGMENT_CHOICE, SEGMENT_FACTS, SEGMENT_LINE, SEGMENT_MARK, SEGMENT_PROFILE, SEGMENT_TIME,
    SPACE, TOP_LINE,
};
use crate::compose::tiles::segment::{Answer, Card, Words};
use device_api::input::Role;
use vana_draw::cue::Icon;
use vana_draw::theme::LAYOUT;

const fn button(action: Action, cue: Option<Icon>) -> Option<Button> {
    Some(Button { action, cue })
}

pub const OFFER: &Builtin = &Builtin {
    tree: offer,
    buttons: Buttons {
        act: button(Action::Page(OnPage::Answer(true)), Some(Icon::Play)),
        back: button(Action::Page(OnPage::Answer(false)), None),
        move_: button(Action::Page(OnPage::Answer(false)), Some(Icon::Back)),
        held: None,
    },
};

pub const RIDE: &Builtin = &Builtin {
    tree: ride,
    buttons: Buttons {
        act: button(Action::Ride(Role::Act), None),
        back: button(Action::Ride(Role::Back), None),
        move_: button(Action::Go(Go::Next), None),
        held: None,
    },
};

const RADAR_UNITS: u8 = crate::screens::ride::RADAR_WIDTH as u8;
const SIDE: u8 = 6;

const fn space(units: u8) -> Node {
    Node::leaf(SPACE, 0, Size::units(units))
}

fn offer() -> Nodes {
    let space_ = &LAYOUT.space;
    let content = Size::CONTENT;
    [
        Node::col(11, Size::grow(1)),
        space(space_.lead),
        Node::leaf(SEGMENT_MARK, 0, content),
        space(space_.gap),
        Node::leaf(SEGMENT_LINE, Words::Name as u8, content),
        space(space_.gap),
        Node::leaf(SEGMENT_LINE, Words::Ahead as u8, content),
        space(space_.pad + space_.gap),
        Node::row(3, content),
        space(space_.pad),
        Node::leaf(SEGMENT_FACTS, Card::Offer as u8, Size::grow(1)),
        space(space_.pad),
        Node::leaf(SPACE, 0, Size::grow(1)),
        Node::row(5, content),
        space(space_.gap),
        Node::leaf(SEGMENT_CHOICE, Answer::Discard as u8, Size::grow(1)),
        space(space_.gap),
        Node::leaf(SEGMENT_CHOICE, Answer::Start as u8, Size::grow(1)),
        space(space_.gap),
        space(space_.gap),
    ]
    .into_iter()
    .collect()
}

fn ride() -> Nodes {
    let (grow, content) = (Size::grow(1), Size::CONTENT);
    let space_ = &LAYOUT.space;
    let radar = When::new(Flags::RADAR, Flags::NONE);
    [
        Node::col(3, grow),
        Node::leaf(TOP_LINE, 0, content),
        rule(),
        Node::row(2, grow),
        Node::leaf(SPACE, 0, Size::units(RADAR_UNITS)).when(radar),
        Node::row(3, grow),
        space(SIDE),
        Node::col(9, grow),
        space(space_.pad),
        Node::leaf(SEGMENT_LINE, Words::Head as u8, content),
        space(space_.gap),
        Node::leaf(SEGMENT_TIME, 0, content),
        space(space_.gap),
        Node::leaf(SEGMENT_FACTS, Card::Live as u8, content),
        space(space_.gap),
        Node::leaf(SEGMENT_PROFILE, 0, grow),
        space(space_.pad),
        space(SIDE),
    ]
    .into_iter()
    .collect()
}
