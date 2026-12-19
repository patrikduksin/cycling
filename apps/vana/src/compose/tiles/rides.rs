//! The RIDES page's tiles: its heading, a row for each ride in view, and
//! one ride's numbers.
use crate::compose::data::Data;
use crate::compose::input::{Action, ListAct};
use crate::compose::kit::px;
use crate::compose::solve::Placed;
use crate::compose::tile::{Arg, Form, Forms, Tile, forms};
use crate::screens::rides::{DETAILS, Facts, ROWS, widest_day};
use vana_draw::canvas::{Canvas, Shape};
use vana_draw::chrome::Align;
use vana_draw::scaled::Scaled;
use vana_draw::text::Text;
use vana_draw::theme::LAYOUT;

pub const ROW_UNITS: u8 = 44;
const FACT_UNITS: u8 = 22;
const TITLE: &[u8] = b"Rides";
const WIDEST_PLACE: &[u8] = b"64 of 64";
const UNSAVED: &[u8] = b"Sync it to delete it";

/// "Rides", and where the focus is in a list longer than a screen.
pub struct Head;

fn head(placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
    let Some(shown) = data.rides_page() else {
        return;
    };
    let theme = data.theme();
    let rect = placed.rect.rect();
    let (heading, note) = (at.face(LAYOUT.face.heading), at.face(LAYOUT.face.note));
    let base = rect.bottom;
    let mut place = Text::<24>::new();
    shown.place(&mut place);
    let run = out.fit(
        &[note],
        place.as_bytes(),
        rect.width(),
        rect.right,
        base,
        Align::Right,
        theme.sub,
    );
    let room = run
        .left
        .saturating_sub(rect.left + px(at, LAYOUT.space.gap));
    out.fit(
        &[heading],
        TITLE,
        room.max(heading.fit_width(TITLE)),
        rect.left,
        base,
        Align::Left,
        theme.text,
    );
}

impl Tile for Head {
    type Arg = ();
    const NAME: &'static str = "rides head";

    fn forms((): (), at: &Scaled) -> Forms {
        let (heading, note) = (at.face(LAYOUT.face.heading), at.face(LAYOUT.face.note));
        let width =
            heading.fit_width(TITLE) + px(at, LAYOUT.space.gap) + note.fit_width(WIDEST_PLACE);
        forms(&[Form {
            width: width as u16,
            height: heading.fit_height() as u16,
            shapes: 0,
            runs: 2,
        }])
    }

    fn prepare((): (), placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        head(placed, at, data, out);
    }
}

/// One ride in view: its start over its time and distance, ringed while
/// the buttons have it. The first row says why the list is empty. A tap
/// opens the ride in it.
pub struct Row;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InView(pub u8);

impl Arg for InView {
    fn decode(raw: u8) -> Option<Self> {
        (usize::from(raw) < ROWS).then_some(Self(raw))
    }

    fn encode(self) -> u8 {
        self.0
    }
}

fn row(InView(at_row): InView, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
    let Some(shown) = data.rides_page() else {
        return;
    };
    let theme = data.theme();
    let rect = placed.rect.rect();
    let (label, note) = (at.face(LAYOUT.face.label), at.face(LAYOUT.face.note));
    let middle = (rect.top + rect.bottom) / 2;
    let Some((facts, focused)) = shown.row(usize::from(at_row)) else {
        if let (0, Some(says)) = (at_row, shown.note()) {
            out.fit(
                &[label, note],
                says.as_bytes(),
                rect.width(),
                (rect.left + rect.right) / 2,
                middle + usize::from(label.cap) / 2,
                Align::Center,
                theme.sub,
            );
        }
        return;
    };
    let radius = px(at, LAYOUT.radius.card);
    let inside = if focused {
        out.shape(Shape::Panel {
            rect,
            radius,
            color: theme.focus,
        });
        rect.inset(px(at, LAYOUT.space.ring))
    } else {
        rect
    };
    out.shape(Shape::Panel {
        rect: inside,
        radius,
        color: theme.card,
    });
    let gutter = px(at, LAYOUT.space.gutter);
    let (left, width) = (rect.left + gutter, rect.width().saturating_sub(2 * gutter));
    let gap = px(at, LAYOUT.space.tight);
    let mut when = Text::<24>::new();
    facts.when(&mut when);
    out.fit(
        &[label, note],
        when.as_bytes(),
        width,
        left,
        middle.saturating_sub(gap / 2),
        Align::Left,
        theme.text,
    );
    let mut summary = Text::<24>::new();
    facts.summary(&mut summary);
    out.fit(
        &[note],
        summary.as_bytes(),
        width,
        left,
        middle + gap / 2 + usize::from(note.cap),
        Align::Left,
        theme.sub,
    );
}

impl Tile for Row {
    type Arg = InView;
    const NAME: &'static str = "ride row";

    fn forms(_: InView, at: &Scaled) -> Forms {
        let (label, note) = (at.face(LAYOUT.face.label), at.face(LAYOUT.face.note));
        let widest = widest_day(label).max(note.fit_width(Facts::WIDEST_SUMMARY));
        forms(&[Form {
            width: (2 * px(at, LAYOUT.space.gutter) + widest) as u16,
            height: px(at, ROW_UNITS) as u16,
            shapes: 2,
            runs: 2,
        }])
    }

    fn prepare(arg: InView, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        row(arg, placed, at, data, out);
    }

    fn action(InView(at_row): InView) -> Option<Action> {
        Some(Action::List(ListAct::Tap(u16::from(at_row))))
    }
}

/// One ride: its start, then a card of its time, distance, climb, power
/// and heart rate. A ride the phone has not confirmed says it must sync
/// before it can go.
pub struct Ride;

fn ride(placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
    let Some(shown) = data.rides_page() else {
        return;
    };
    let facts = &shown.ride;
    let theme = data.theme();
    let rect = placed.rect.rect();
    let (heading, label, note) = (
        at.face(LAYOUT.face.heading),
        at.face(LAYOUT.face.label),
        at.face(LAYOUT.face.note),
    );
    let mut when = Text::<24>::new();
    facts.when(&mut when);
    let title = rect.top + heading.fit_height();
    out.fit(
        &[heading, label],
        when.as_bytes(),
        rect.width(),
        rect.left,
        title,
        Align::Left,
        theme.text,
    );
    let gap = px(at, LAYOUT.space.gap);
    let card = vana_draw::chrome::Rect {
        top: title + gap,
        bottom: title + gap + card_height(at),
        ..rect
    };
    out.shape(Shape::Panel {
        rect: card,
        radius: px(at, LAYOUT.radius.card),
        color: theme.card,
    });
    let gutter = px(at, LAYOUT.space.gutter);
    let (left, right) = (card.left + gutter, card.right - gutter);
    let step = px(at, FACT_UNITS);
    for (index, (name, value)) in facts.rows().iter().enumerate() {
        let base = card.top + gap + index * step + step / 2 + usize::from(label.cap) / 2;
        let run = out.fit(
            &[label, note],
            value.as_bytes(),
            right - left,
            right,
            base,
            Align::Right,
            theme.text,
        );
        let room = run.left.saturating_sub(left + px(at, LAYOUT.space.gap));
        out.fit(
            &[note],
            name.as_bytes(),
            room,
            left,
            base,
            Align::Left,
            theme.sub,
        );
    }
    if facts.unsaved {
        out.fit(
            &[note],
            UNSAVED,
            rect.width(),
            (rect.left + rect.right) / 2,
            card.bottom + gap + usize::from(note.cap),
            Align::Center,
            theme.sub,
        );
    }
}

fn card_height(at: &Scaled) -> usize {
    DETAILS * px(at, FACT_UNITS) + 2 * px(at, LAYOUT.space.gap)
}

impl Tile for Ride {
    type Arg = ();
    const NAME: &'static str = "ride facts";

    fn forms((): (), at: &Scaled) -> Forms {
        let (heading, label, note) = (
            at.face(LAYOUT.face.heading),
            at.face(LAYOUT.face.label),
            at.face(LAYOUT.face.note),
        );
        let gap = px(at, LAYOUT.space.gap);
        let row = note.fit_width(b"AVG POWER") + gap + label.fit_width(Facts::WIDEST_VALUE);
        let width = (2 * px(at, LAYOUT.space.gutter) + row)
            .max(widest_day(label))
            .max(note.fit_width(UNSAVED));
        let height = heading.fit_height() + gap + card_height(at) + gap + note.fit_height();
        forms(&[Form {
            width: width as u16,
            height: height as u16,
            shapes: 1,
            runs: 2 + 2 * DETAILS as u8,
        }])
    }

    fn prepare((): (), placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        ride(placed, at, data, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_names_its_place_in_view() {
        for at_row in 0..ROWS as u8 {
            assert_eq!(InView::decode(at_row), Some(InView(at_row)));
            assert_eq!(
                Row::action(InView(at_row)),
                Some(Action::List(ListAct::Tap(u16::from(at_row))))
            );
        }
        assert_eq!(InView::decode(ROWS as u8), None);
    }
}
