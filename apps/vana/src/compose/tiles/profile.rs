//! The PROFILE page's tiles: a row for each field the rider sets, and the
//! card of power zones and heart rates they give.
use crate::compose::data::Data;
use crate::compose::input::{Action, OnPage};
use crate::compose::kit::px;
use crate::compose::solve::Placed;
use crate::compose::tile::{Arg, Form, Forms, Tile, forms};
use crate::screens::profile::Field;
use vana_domain::ride::zones::{POWER_ZONE_NAMES, POWER_ZONES};
use vana_draw::canvas::{Canvas, Shape};
use vana_draw::chrome::{Align, Rect};
use vana_draw::scaled::Scaled;
use vana_draw::text::Text;
use vana_draw::theme::LAYOUT;

pub const FIELD_UNITS: u8 = 26;
pub const ZONE_UNITS: u8 = 16;
const SWATCH: u8 = 4;
const SWATCH_UNITS: u8 = 11;
const WIDEST_VALUE: &[u8] = b"NOT PAIRED";
const WIDEST_WATTS: &[u8] = b"000-000 W";
const WIDEST_HEART: &[u8] = b"MAX HR 210  LTHR 220";

/// One field's row: its name on the left, its value on the right. On the
/// page that lists them, ACT or a tap edits it; on the editing page it only
/// shows, filled while it is the one the buttons step.
pub struct FieldRow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub field: Field,
    pub edits: bool,
}

const INERT: u8 = 4;

impl Arg for Row {
    fn decode(raw: u8) -> Option<Self> {
        let field = *Field::ALL.get(usize::from(raw % INERT))?;
        (raw < 2 * INERT).then_some(Self {
            field,
            edits: raw < INERT,
        })
    }

    fn encode(self) -> u8 {
        let at = Field::ALL
            .iter()
            .position(|f| *f == self.field)
            .unwrap_or(0) as u8;
        if self.edits { at } else { at + INERT }
    }

    fn label(self) -> &'static str {
        self.field.label()
    }
}

fn field_row(
    row: Row,
    placed: &Placed,
    at: &Scaled,
    data: &dyn Data,
    focused: bool,
    out: &mut Canvas,
) {
    let Some(shown) = data.profile_page() else {
        return;
    };
    let theme = data.theme();
    let rect = placed.rect.rect();
    let radius = px(at, LAYOUT.radius.card);
    let editing = shown.editing == Some(row.field);
    let (fill, ink, sub) = if editing {
        let fill = theme.info;
        (fill, theme.on_tone, theme.on_tone)
    } else {
        (theme.card, theme.text, theme.sub)
    };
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
        color: fill,
    });
    let (note, label) = (at.face(LAYOUT.face.note), at.face(LAYOUT.face.label));
    let gutter = px(at, LAYOUT.space.gutter);
    let (left, right) = (rect.left + gutter, rect.right - gutter);
    let middle = (rect.top + rect.bottom) / 2;
    let mut value = Text::<12>::new();
    shown.write(row.field, &mut value);
    let run = out.fit(
        &[label],
        value.as_bytes(),
        right - left,
        right,
        middle + usize::from(label.cap) / 2,
        Align::Right,
        ink,
    );
    let room = run.left.saturating_sub(left + px(at, LAYOUT.space.gap));
    out.fit(
        &[note],
        row.field.label().as_bytes(),
        room,
        left,
        middle + usize::from(note.cap) / 2,
        Align::Left,
        sub,
    );
}

impl Tile for FieldRow {
    type Arg = Row;
    const NAME: &'static str = "profile field";

    fn forms(row: Row, at: &Scaled) -> Forms {
        let (note, label) = (at.face(LAYOUT.face.note), at.face(LAYOUT.face.label));
        let space = &LAYOUT.space;
        let width = 2 * px(at, space.gutter)
            + px(at, space.gap)
            + note.fit_width(row.field.label().as_bytes())
            + label.fit_width(WIDEST_VALUE);
        forms(&[Form {
            width: width as u16,
            height: px(at, FIELD_UNITS) as u16,
            shapes: 2,
            runs: 2,
        }])
    }

    fn prepare(row: Row, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        field_row(row, placed, at, data, false, out);
    }

    fn focused(row: Row, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        field_row(row, placed, at, data, true, out);
    }

    fn action(row: Row) -> Option<Action> {
        let at = Field::ALL.iter().position(|f| *f == row.field)? as u8;
        row.edits.then_some(Action::Page(OnPage::Item(at)))
    }
}

/// TrainerRoad's seven power zones as watts from the rider's FTP, each by
/// its colour, then the heart rates the age gives.
pub struct Zones;

/// The rows the card holds: the zones, then the heart rates.
const ROWS: usize = POWER_ZONES + 1;

fn zones(placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
    let Some(shown) = data.profile_page() else {
        return;
    };
    let theme = data.theme();
    let rect = placed.rect.rect();
    out.shape(Shape::Panel {
        rect,
        radius: px(at, LAYOUT.radius.card),
        color: theme.card,
    });
    let face = at.face(LAYOUT.face.tag);
    let (left, right) = (rect.left, rect.right - px(at, LAYOUT.space.tight));
    let row = px(at, ZONE_UNITS);
    let top = rect.top + rect.height().saturating_sub(ROWS * row) / 2;
    let base = |at_row: usize| top + at_row * row + row / 2 + usize::from(face.cap) / 2;
    let (swatch, tall) = (px(at, SWATCH), px(at, SWATCH_UNITS));
    let words_left = left + swatch + px(at, LAYOUT.space.tight);
    for zone in 0..POWER_ZONES {
        let (tag, name, watts) = shown.zone(zone);
        let middle = top + zone * row + row / 2;
        out.shape(Shape::Bar {
            rect: Rect {
                left,
                top: middle - tall / 2,
                right: left + swatch,
                bottom: middle - tall / 2 + tall,
            },
            radius: px(at, LAYOUT.radius.bar),
            color: theme.zone[zone],
        });
        let run = out.fit(
            &[face],
            watts.as_bytes(),
            right - left,
            right,
            base(zone),
            Align::Right,
            theme.text,
        );
        let mut words = Text::<16>::new();
        let _ = words.push_str(tag.as_str());
        let _ = words.push_str(" ");
        let _ = words.push_str(name);
        let room = run
            .left
            .saturating_sub(words_left + px(at, LAYOUT.space.tight));
        out.fit(
            &[face],
            words.as_bytes(),
            room,
            words_left,
            base(zone),
            Align::Left,
            theme.text,
        );
    }
    let mut heart = Text::<24>::new();
    shown.heart(&mut heart);
    out.fit(
        &[face],
        heart.as_bytes(),
        right - words_left,
        words_left,
        base(POWER_ZONES),
        Align::Left,
        theme.sub,
    );
}

/// The width the card's widest row needs, from its zone bars on the left
/// edge.
fn widest(at: &Scaled) -> usize {
    let face = at.face(LAYOUT.face.tag);
    let names = POWER_ZONE_NAMES.iter().map(|name| {
        let mut words = Text::<16>::new();
        let _ = words.push_str("Z0 ");
        let _ = words.push_str(name);
        face.fit_width(words.as_bytes())
    });
    let zone = names.max().unwrap_or(0) + px(at, LAYOUT.space.tight) + face.fit_width(WIDEST_WATTS);
    px(at, SWATCH) + px(at, LAYOUT.space.tight) + zone.max(face.fit_width(WIDEST_HEART))
}

impl Tile for Zones {
    type Arg = ();
    const NAME: &'static str = "power zones";

    fn forms((): (), at: &Scaled) -> Forms {
        forms(&[Form {
            width: (px(at, LAYOUT.space.tight) + widest(at)) as u16,
            height: (ROWS * px(at, ZONE_UNITS) + 2 * px(at, LAYOUT.space.gap)) as u16,
            shapes: 1 + POWER_ZONES as u8,
            runs: 2 * POWER_ZONES as u8 + 1,
        }])
    }

    fn prepare((): (), placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        zones(placed, at, data, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::profile::Shown;

    #[test]
    fn a_row_s_setting_byte_names_its_field_and_whether_it_edits() {
        for field in Field::ALL {
            for edits in [true, false] {
                let row = Row { field, edits };
                assert_eq!(Row::decode(row.encode()), Some(row));
            }
        }
        assert_eq!(Row::decode(8), None);
        assert_eq!(Row::decode(u8::MAX), None);
    }

    #[test]
    fn the_card_says_the_heart_rates_the_age_gives() {
        let rider = vana_domain::ride::rider::Rider::decode([0, 41, 0]).unwrap();
        let profile = vana_domain::ride::zones::TrainingProfile::new(215, 161).unwrap();
        let mut heart = Text::<24>::new();
        Shown::of(profile, rider, None).heart(&mut heart);
        assert_eq!(heart.as_str(), "MAX HR 179  LTHR 161");
    }
}
