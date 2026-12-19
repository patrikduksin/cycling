//! The live segment's tiles: the offer's flag, its words and its two
//! buttons, the attempt's time and verdict, the facts of either as a card,
//! and the box the profile is painted in. Each draws nothing unless a
//! segment shows (`Data::segment`).
use crate::compose::data::Data;
use crate::compose::input::{Action, OnPage};
use crate::compose::kit::facts::{Line as CardLine, card_width, draw_card};
use crate::compose::kit::{item, px, symbol};
use crate::compose::solve::Placed;
use crate::compose::tile::{Arg, Form, Forms, Tile, forms};
use crate::screens::segment::Shown;
use vana_draw::canvas::Canvas;
use vana_draw::chrome::Align;
use vana_draw::icons::Symbol;
use vana_draw::scaled::Scaled;
use vana_draw::text::Text;
use vana_draw::theme::{LAYOUT, Tone};

const AHEAD: &[u8] = b"Segment ahead";
const WIDEST_NAME: &[u8] = b"SEGMENT";
const WIDEST_PROGRESS: &[u8] = b"88.8/88.8 km";
const WIDEST_TIME: &[u8] = b"88:88";
const WIDEST_VERDICT: &[u8] = b"Starts at the line";
const WIDEST_LABEL: &[u8] = b"Distance";
const WIDEST_VALUE: &[u8] = b"88.8 km";

static FLAG: symbol::Spec = symbol::Spec {
    name: "SEGMENT",
    symbol: Symbol::Flag,
    tone: Tone::Info,
    disc: Some(LAYOUT.space.badge),
    saved_only: false,
};

static DISCARD: item::Spec = item::Spec {
    label: "DISCARD",
    symbol: Some(Symbol::Chevron),
    tone: Tone::Text,
    solid: false,
    action: Action::Page(OnPage::Answer(false)),
};

static START: item::Spec = item::Spec {
    label: "START",
    symbol: Some(Symbol::Play),
    tone: Tone::Good,
    solid: true,
    action: Action::Page(OnPage::Answer(true)),
};

/// An arg whose raw byte names one of its values.
macro_rules! named {
    ($name:ident { $($value:ident = $raw:literal => $label:literal,)* }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($value = $raw,)*
        }

        impl $name {
            const LABELS: &[&str] = &[$($label,)*];
        }

        impl Arg for $name {
            fn decode(raw: u8) -> Option<Self> {
                [$(Self::$value,)*].into_iter().find(|value| *value as u8 == raw)
            }

            fn encode(self) -> u8 {
                self as u8
            }

            fn label(self) -> &'static str {
                Self::LABELS[self as usize]
            }
        }
    };
}

named!(Words {
    Name = 0 => "NAME",
    Ahead = 1 => "AHEAD",
    Head = 2 => "HEAD",
});

named!(Card {
    Offer = 0 => "OFFER",
    Live = 1 => "LIVE",
});

named!(Answer {
    Discard = 0 => "DISCARD",
    Start = 1 => "START",
});

/// The segment's flag on a disc, over the offer's words.
pub struct Mark;

impl Tile for Mark {
    type Arg = ();
    const NAME: &'static str = "segment mark";

    fn forms((): (), at: &Scaled) -> Forms {
        forms(&[symbol::form(&FLAG, at)])
    }

    fn prepare((): (), placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        if data.segment().is_some() {
            symbol::draw(&FLAG, placed, at, data, out);
        }
    }
}

/// The segment's name as a title, "Segment ahead" under it, or the live
/// page's head: the name, and how far along of its length.
pub struct Line;

impl Tile for Line {
    type Arg = Words;
    const NAME: &'static str = "segment line";

    fn forms(words: Words, at: &Scaled) -> Forms {
        let (heading, label, note) = (
            at.face(LAYOUT.face.heading),
            at.face(LAYOUT.face.label),
            at.face(LAYOUT.face.note),
        );
        let form = match words {
            Words::Name => Form::text(heading, WIDEST_NAME),
            Words::Ahead => Form::text(note, AHEAD),
            Words::Head => Form {
                width: (label.fit_width(WIDEST_NAME)
                    + px(at, LAYOUT.space.gap)
                    + note.fit_width(WIDEST_PROGRESS)) as u16,
                height: label.fit_height() as u16,
                shapes: 0,
                runs: 2,
            },
        };
        forms(&[form])
    }

    fn prepare(words: Words, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        let Some(shown) = data.segment() else {
            return;
        };
        let theme = data.theme();
        let rect = placed.rect.rect();
        let (heading, label, note) = (
            at.face(LAYOUT.face.heading),
            at.face(LAYOUT.face.label),
            at.face(LAYOUT.face.note),
        );
        let centre = (rect.left + rect.right) / 2;
        match words {
            Words::Name => {
                out.fit(
                    &[heading, label, note],
                    shown.name(),
                    rect.width(),
                    centre,
                    rect.bottom,
                    Align::Center,
                    theme.text,
                );
            }
            Words::Ahead => {
                out.fit(
                    &[note],
                    AHEAD,
                    rect.width(),
                    centre,
                    rect.bottom,
                    Align::Center,
                    theme.sub,
                );
            }
            Words::Head => {
                let mut progress = Text::<16>::new();
                shown.progress(&mut progress);
                let beside = rect
                    .width()
                    .saturating_sub(note.fit_width(progress.as_bytes()) + px(at, LAYOUT.space.gap));
                // A name too long to share the line keeps it: To go says
                // the same as the progress.
                let room = if note.fit_width(shown.name()) <= beside {
                    let run = out.fit(
                        &[note],
                        progress.as_bytes(),
                        rect.width(),
                        rect.right,
                        rect.bottom,
                        Align::Right,
                        theme.sub,
                    );
                    run.left
                        .saturating_sub(rect.left + px(at, LAYOUT.space.gap))
                } else {
                    rect.width()
                };
                out.fit(
                    &[label, note],
                    shown.name(),
                    room,
                    rect.left,
                    rect.bottom,
                    Align::Left,
                    theme.text,
                );
            }
        }
    }
}

/// The attempt's time, large, over how it stands against the PR.
pub struct Time;

impl Tile for Time {
    type Arg = ();
    const NAME: &'static str = "segment time";

    fn forms((): (), at: &Scaled) -> Forms {
        let label = at.face(LAYOUT.face.label);
        let gap = px(at, LAYOUT.space.tight);
        let look = |face| {
            let face = at.face(face);
            Form {
                width: face
                    .fit_width(WIDEST_TIME)
                    .max(label.fit_width(WIDEST_VERDICT)) as u16,
                height: (face.fit_height() + gap + label.fit_height()) as u16,
                shapes: 0,
                runs: 2,
            }
        };
        forms(&[look(LAYOUT.face.hero_narrow), look(LAYOUT.face.digits)])
    }

    fn prepare((): (), placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        let Some(shown) = data.segment() else {
            return;
        };
        let theme = data.theme();
        let rect = placed.rect.rect();
        let face = match placed.form {
            0 => at.face(LAYOUT.face.hero_narrow),
            _ => at.face(LAYOUT.face.digits),
        };
        let label = at.face(LAYOUT.face.label);
        let centre = (rect.left + rect.right) / 2;
        let mut time = Text::<12>::new();
        shown.elapsed(&mut time);
        out.fit(
            &[face],
            time.as_bytes(),
            rect.width(),
            centre,
            rect.top + face.fit_height(),
            Align::Center,
            theme.text,
        );
        let mut verdict = Text::<24>::new();
        let tone = shown.verdict(&mut verdict);
        out.fit(
            &[label],
            verdict.as_bytes(),
            rect.width(),
            centre,
            rect.bottom,
            Align::Center,
            theme.tone(tone),
        );
    }
}

/// The offer's distance and PR, or the attempt's PR, distance to go and
/// grade, as a card.
pub struct Facts;

impl Card {
    const fn rows(self) -> usize {
        match self {
            Self::Offer => 2,
            Self::Live => 3,
        }
    }

    const fn row_units(self) -> u8 {
        match self {
            Self::Offer => LAYOUT.space.row,
            Self::Live => LAYOUT.space.dense_row,
        }
    }
}

fn card_lines(card: Card, shown: &Shown, values: &mut [Text<12>; 3]) {
    match card {
        Card::Offer => {
            crate::screens::segment::distance(&mut values[0], shown.length_m);
            shown.pr(&mut values[1]);
        }
        Card::Live => {
            shown.pr(&mut values[0]);
            shown.to_go(&mut values[1]);
            shown.grade(&mut values[2]);
        }
    }
}

impl Tile for Facts {
    type Arg = Card;
    const NAME: &'static str = "segment facts";

    fn forms(card: Card, at: &Scaled) -> Forms {
        let (note, label) = (at.face(LAYOUT.face.note), at.face(LAYOUT.face.label));
        let rows = card.rows();
        forms(&[Form {
            width: card_width(
                at,
                note.fit_width(WIDEST_LABEL),
                label.fit_width(WIDEST_VALUE),
            ) as u16,
            height: (rows * px(at, card.row_units())) as u16,
            shapes: rows as u8,
            runs: 2 * rows as u8,
        }])
    }

    fn prepare(card: Card, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        let Some(shown) = data.segment() else {
            return;
        };
        let theme = data.theme();
        let mut values = [const { Text::<12>::new() }; 3];
        card_lines(card, shown, &mut values);
        let labels: &[&[u8]] = match card {
            Card::Offer => &[b"Distance", b"PR"],
            Card::Live => &[b"PR", b"To go", b"Grade"],
        };
        let pr_row = match card {
            Card::Offer => 1,
            Card::Live => 0,
        };
        let lines = labels
            .iter()
            .zip(&values)
            .enumerate()
            .map(|(at, (label, value))| {
                let none = at == pr_row && shown.pr_ms.is_none();
                CardLine {
                    label,
                    value: value.as_bytes(),
                    color: if none { theme.sub } else { theme.text },
                }
            });
        draw_card(out, at, theme, placed.rect.rect(), card.row_units(), lines);
    }
}

/// The box the segment's profile is painted in, after the canvas
/// (`screens::segment::Profile`).
pub struct Profile;

impl Tile for Profile {
    type Arg = ();
    const NAME: &'static str = "segment profile";

    fn forms((): (), at: &Scaled) -> Forms {
        forms(&[Form {
            width: px(at, 60) as u16,
            height: px(at, LAYOUT.space.chart) as u16,
            shapes: 0,
            runs: 0,
        }])
    }

    fn prepare((): (), _: &Placed, _: &Scaled, _: &dyn Data, _: &mut Canvas) {}
}

/// DISCARD or START, as the offer's two buttons; ACT or a tap answers.
pub struct Choice;

impl Answer {
    fn spec(self) -> &'static item::Spec {
        match self {
            Self::Discard => &DISCARD,
            Self::Start => &START,
        }
    }
}

impl Tile for Choice {
    type Arg = Answer;
    const NAME: &'static str = "segment choice";

    fn forms(answer: Answer, at: &Scaled) -> Forms {
        let width = item::shared_width(at, &[&DISCARD, &START]);
        forms(&[item::form(answer.spec(), width, at)])
    }

    fn prepare(answer: Answer, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        if data.segment().is_some() {
            item::draw(answer.spec(), placed, at, data, false, out);
        }
    }

    fn focused(answer: Answer, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        if data.segment().is_some() {
            item::draw(answer.spec(), placed, at, data, true, out);
        }
    }

    fn action(answer: Answer) -> Option<Action> {
        Some(answer.spec().action)
    }
}
