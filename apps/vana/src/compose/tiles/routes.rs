//! The ROUTES page's tiles: its heading, a row for each route, one route's
//! name and numbers, and the box its outline is painted in.
use crate::compose::data::Data;
use crate::compose::input::{Action, ListAct};
use crate::compose::kit::px;
use crate::compose::solve::Placed;
use crate::compose::tile::{Arg, Form, Forms, Tile, forms};
use crate::screens::routes::{Facts, ROWS};
use vana_draw::canvas::{Canvas, Shape};
use vana_draw::chrome::{Align, Rect};
use vana_draw::scaled::Scaled;
use vana_draw::text::Text;
use vana_draw::theme::LAYOUT;

pub const ROW_UNITS: u8 = 44;
const FACT_UNITS: u8 = 22;
const FACTS: usize = 3;
const TITLE: &[u8] = b"Routes";
const WIDEST_COUNT: &[u8] = b"5/5";
const WIDEST_TAG: &[u8] = b"STRAVA";
const EMPTY: &[u8] = b"No routes yet";
const HOW: &[u8] = b"Add them in the phone app";

/// "Routes", and how many are kept of five.
pub struct Head;

impl Tile for Head {
    type Arg = ();
    const NAME: &'static str = "routes head";

    fn forms((): (), at: &Scaled) -> Forms {
        let (heading, note) = (at.face(LAYOUT.face.heading), at.face(LAYOUT.face.note));
        let width =
            heading.fit_width(TITLE) + px(at, LAYOUT.space.gap) + note.fit_width(WIDEST_COUNT);
        forms(&[Form {
            width: width as u16,
            height: heading.fit_height() as u16,
            shapes: 0,
            runs: 2,
        }])
    }

    fn prepare((): (), placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        let Some(shown) = data.routes_page() else {
            return;
        };
        let theme = data.theme();
        let rect = placed.rect.rect();
        let (heading, note) = (at.face(LAYOUT.face.heading), at.face(LAYOUT.face.note));
        let mut count = Text::<8>::new();
        shown.count(&mut count);
        let run = out.fit(
            &[note],
            count.as_bytes(),
            rect.width(),
            rect.right,
            rect.bottom,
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
            rect.bottom,
            Align::Left,
            theme.text,
        );
    }
}

/// One route: its name and source over its distance and climb, a dot on
/// the one loaded, ringed while the buttons have it. With none kept the
/// first row says where routes come from. A tap opens the route in it.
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
    let Some(shown) = data.routes_page() else {
        return;
    };
    let theme = data.theme();
    let rect = placed.rect.rect();
    let (label, note) = (at.face(LAYOUT.face.label), at.face(LAYOUT.face.note));
    let middle = (rect.top + rect.bottom) / 2;
    let gap = px(at, LAYOUT.space.tight);
    let Some((facts, focused)) = shown.row(usize::from(at_row)) else {
        if at_row == 0 && shown.rows.is_empty() {
            let centre = (rect.left + rect.right) / 2;
            for (words, face, base) in [
                (EMPTY, label, middle.saturating_sub(gap / 2)),
                (HOW, note, middle + gap / 2 + usize::from(note.cap)),
            ] {
                out.fit(
                    &[face, note],
                    words,
                    rect.width(),
                    centre,
                    base,
                    Align::Center,
                    theme.sub,
                );
            }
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
    let (mut left, right) = (rect.left + gutter, rect.right - gutter);
    let top_base = middle.saturating_sub(gap / 2);
    if facts.active {
        let quarter = |v: usize| (v * 4) as i32;
        let r = quarter(px(at, 3));
        out.shape(Shape::Disc {
            cx: quarter(left) + r,
            cy: quarter(top_base) - quarter(usize::from(label.cap)) / 2,
            radius: r,
            color: theme.good,
        });
        left += px(at, 3) * 2 + px(at, LAYOUT.space.tight);
    }
    let tag = out.fit(
        &[note],
        facts.tag.words().as_bytes(),
        right - left,
        right,
        top_base,
        Align::Right,
        theme.sub,
    );
    let room = tag.left.saturating_sub(left + px(at, LAYOUT.space.gap));
    out.fit(
        &[label, note],
        facts.name().as_bytes(),
        room,
        left,
        top_base,
        Align::Left,
        theme.text,
    );
    let mut summary = Text::<24>::new();
    facts.summary(&mut summary);
    out.fit(
        &[note],
        summary.as_bytes(),
        right - left,
        left,
        middle + gap / 2 + usize::from(note.cap),
        Align::Left,
        theme.sub,
    );
}

impl Tile for Row {
    type Arg = InView;
    const NAME: &'static str = "route row";

    fn forms(_: InView, at: &Scaled) -> Forms {
        let (label, note) = (at.face(LAYOUT.face.label), at.face(LAYOUT.face.note));
        let top =
            label.fit_width(b"WWWWWWW") + px(at, LAYOUT.space.gap) + note.fit_width(WIDEST_TAG);
        let widest = top
            .max(note.fit_width(Facts::WIDEST_SUMMARY))
            .max(note.fit_width(HOW));
        forms(&[Form {
            width: (2 * px(at, LAYOUT.space.gutter) + widest) as u16,
            height: px(at, ROW_UNITS) as u16,
            shapes: 3,
            runs: 3,
        }])
    }

    fn prepare(arg: InView, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        row(arg, placed, at, data, out);
    }

    fn action(InView(at_row): InView) -> Option<Action> {
        Some(Action::List(ListAct::Tap(u16::from(at_row))))
    }
}

/// One route: its name, then a card of its distance, climb and the way to
/// its start.
pub struct Route;

fn card_height(at: &Scaled) -> usize {
    FACTS * px(at, FACT_UNITS) + 2 * px(at, LAYOUT.space.gap)
}

fn route(placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
    let Some(shown) = data.routes_page() else {
        return;
    };
    let facts = &shown.route;
    let theme = data.theme();
    let rect = placed.rect.rect();
    let (heading, label, note) = (
        at.face(LAYOUT.face.heading),
        at.face(LAYOUT.face.label),
        at.face(LAYOUT.face.note),
    );
    let title = rect.top + heading.fit_height();
    let tag = out.fit(
        &[note],
        facts.tag.words().as_bytes(),
        rect.width(),
        rect.right,
        title,
        Align::Right,
        theme.sub,
    );
    let room = tag
        .left
        .saturating_sub(rect.left + px(at, LAYOUT.space.gap));
    out.fit(
        &[heading, label, note],
        facts.name().as_bytes(),
        room,
        rect.left,
        title,
        Align::Left,
        theme.text,
    );
    let gap = px(at, LAYOUT.space.gap);
    let card = Rect {
        top: title + gap,
        bottom: title + gap + card_height(at),
        ..rect
    };
    out.shape(Shape::Panel {
        rect: card,
        radius: px(at, LAYOUT.radius.card),
        color: theme.card,
    });
    let (mut distance, mut ascent, mut start) =
        (Text::<12>::new(), Text::<12>::new(), Text::<12>::new());
    facts.distance(&mut distance);
    facts.ascent(&mut ascent);
    shown.start.words(&mut start);
    let gutter = px(at, LAYOUT.space.gutter);
    let (left, right) = (card.left + gutter, card.right - gutter);
    let step = px(at, FACT_UNITS);
    let rows = [
        ("DISTANCE", &distance),
        ("CLIMB", &ascent),
        ("TO START", &start),
    ];
    for (index, (name, value)) in rows.into_iter().enumerate() {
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
}

impl Tile for Route {
    type Arg = ();
    const NAME: &'static str = "route facts";

    fn forms((): (), at: &Scaled) -> Forms {
        let (heading, label, note) = (
            at.face(LAYOUT.face.heading),
            at.face(LAYOUT.face.label),
            at.face(LAYOUT.face.note),
        );
        let gap = px(at, LAYOUT.space.gap);
        let row = note.fit_width(b"DISTANCE") + gap + label.fit_width(b"9999.9 km NW");
        let width = 2 * px(at, LAYOUT.space.gutter) + row;
        let height = heading.fit_height() + gap + card_height(at);
        forms(&[Form {
            width: width as u16,
            height: height as u16,
            shapes: 1,
            runs: 2 + 2 * FACTS as u8,
        }])
    }

    fn prepare((): (), placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        route(placed, at, data, out);
    }
}

/// The box a route's outline is painted in (`screens::routes::Outline`).
pub struct Map;

impl Tile for Map {
    type Arg = ();
    const NAME: &'static str = "route map";

    fn forms((): (), at: &Scaled) -> Forms {
        forms(&[Form {
            width: px(at, 120) as u16,
            height: px(at, 60) as u16,
            shapes: 0,
            runs: 0,
        }])
    }

    fn prepare((): (), _: &Placed, _: &Scaled, _: &dyn Data, _: &mut Canvas) {}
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
