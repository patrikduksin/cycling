//! A ride-grid field: a capital title that carries the unit, with an
//! optional symbol before it and the zone tag (`Z4`) at its right, over a
//! big number at the bottom left. A `%` sits on the number's baseline at
//! two-thirds its size. A reading with a ride average shows it right under
//! the title's row at the right, `AVG 28.4` in the title's face. A field
//! filled by its zone or steepness writes in the fill's ink. Its looks keep
//! room for its slot, the widest number it shows at full size, and for the
//! widest average; a wider number takes the smaller digits.
use super::{px, specs};
use crate::compose::data::{Data, Effort, Metric, Reads};
use crate::compose::solve::Placed;
use crate::compose::tile::{Form, Forms, Tile, forms};
use core::fmt::Write;
use firmware_shell::rendering::font::{FaceRole, SPILL};
use vana_draw::canvas::{Canvas, Shape};
use vana_draw::chrome::Align;
use vana_draw::icons::{StaticIcon, Symbol};
use vana_draw::scaled::Scaled;
use vana_draw::text::Text;
use vana_draw::theme::{LAYOUT, Tone};

pub struct FieldTile;

/// What fills a field behind its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    None,
    /// The effort's current zone, with its tag beside the title.
    Zone(Effort),
    /// The grade's steepness band.
    Steep,
}

/// How the number reads. A number sheds precision or holds at an end
/// before it outgrows the narrowest box a field takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Digits {
    /// As `Metric::write` writes it.
    Metric,
    /// As `Metric::write` writes it, held at this reading at most.
    Upto(i32),
    /// Kilometres from metres with one decimal, up to 999.9.
    Km,
    /// A grade from tenths of a percent: one decimal under 10%, whole
    /// percent from there.
    Grade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ladder {
    Large,
    Medium,
}

#[derive(Debug)]
pub struct Spec {
    /// Capitals naming the metric and its unit, `SPD KM/H`.
    pub title: &'static str,
    pub symbol: Option<Symbol>,
    pub metric: Metric,
    pub digits: Digits,
    pub tone: Tone,
    pub fill: Fill,
    /// The widest number the field shows in the full-size digits.
    pub slot: &'static str,
    pub ladder: Ladder,
    /// The ride's average of the reading, shown in the corner.
    pub avg: Option<Metric>,
}

impl Spec {
    pub const fn label(&self) -> &'static str {
        self.title
    }

    fn write(&self, value: Option<i32>, out: &mut Text<12>) {
        let _ = match (self.digits, value) {
            (Digits::Upto(most), Some(value)) => {
                self.metric.write(Some(value.min(most)), out);
                Ok(())
            }
            (Digits::Km, Some(metres)) => {
                let tenths = (metres.clamp(0, 999_949) + 50) / 100;
                write!(out, "{}.{}", tenths / 10, tenths % 10)
            }
            (Digits::Grade, Some(tenths)) if tenths.abs() >= 100 => {
                let percent = (tenths.clamp(-999, 999) + 5 * tenths.signum()) / 10;
                write!(out, "{percent}%")
            }
            _ => {
                self.metric.write(value, out);
                Ok(())
            }
        };
    }

    const fn percent(&self) -> bool {
        matches!(self.slot.as_bytes().last(), Some(b'%'))
    }
}

specs! {
    /// A ride-grid field. Ids: Stats 0–31, Climb 32–63, Workout 64–95.
    pub enum Field: Spec {
        Pwr = 0 => Spec {
            title: "PWR 3S W",
            symbol: Some(Symbol::Power),
            metric: Metric::Power,
            digits: Digits::Metric,
            tone: Tone::Power,
            fill: Fill::Zone(Effort::Power),
            slot: "888",
            ladder: Ladder::Large,
            avg: Some(Metric::AvgPower),
        },
        Heart = 1 => Spec {
            title: "HEART BPM",
            symbol: Some(Symbol::Heart),
            metric: Metric::Heart,
            digits: Digits::Metric,
            tone: Tone::Heart,
            fill: Fill::Zone(Effort::Heart),
            slot: "188",
            ladder: Ladder::Large,
            avg: Some(Metric::AvgHeart),
        },
        Spd = 2 => Spec {
            title: "SPD KM/H",
            symbol: None,
            metric: Metric::Speed,
            digits: Digits::Metric,
            tone: Tone::Speed,
            fill: Fill::None,
            slot: "88.8",
            ladder: Ladder::Large,
            avg: Some(Metric::AvgSpeed),
        },
        Cad = 3 => Spec {
            title: "CAD RPM",
            symbol: None,
            metric: Metric::Cadence,
            digits: Digits::Metric,
            tone: Tone::Cadence,
            fill: Fill::None,
            slot: "188",
            ladder: Ladder::Large,
            avg: Some(Metric::AvgCadence),
        },
        Grade = 4 => Spec {
            title: "GRADE",
            symbol: Some(Symbol::Ramp),
            metric: Metric::Grade,
            digits: Digits::Grade,
            tone: Tone::Grade,
            fill: Fill::None,
            slot: "8.8%",
            ladder: Ladder::Large,
            avg: None,
        },
        Climb = 5 => Spec {
            title: "CLIMB M",
            symbol: Some(Symbol::Peak),
            metric: Metric::Ascent,
            digits: Digits::Upto(9_999),
            tone: Tone::Text,
            fill: Fill::None,
            slot: "888",
            ladder: Ladder::Large,
            avg: None,
        },
        Dist = 6 => Spec {
            title: "DIST KM",
            symbol: None,
            metric: Metric::Distance,
            digits: Digits::Km,
            tone: Tone::Text,
            fill: Fill::None,
            slot: "88.8",
            ladder: Ladder::Large,
            avg: None,
        },
        Np = 7 => Spec {
            title: "NP W",
            symbol: Some(Symbol::Power),
            metric: Metric::NormalizedPower,
            digits: Digits::Metric,
            tone: Tone::Power,
            fill: Fill::None,
            slot: "888",
            ladder: Ladder::Large,
            avg: None,
        },
        ClimbGrade = 32 => Spec {
            title: "GRADE",
            symbol: Some(Symbol::Ramp),
            metric: Metric::Grade,
            digits: Digits::Grade,
            tone: Tone::Grade,
            fill: Fill::Steep,
            slot: "8.8%",
            ladder: Ladder::Medium,
            avg: None,
        },
        ClimbPwr = 33 => Spec {
            title: "PWR 3S W",
            symbol: Some(Symbol::Power),
            metric: Metric::Power,
            digits: Digits::Metric,
            tone: Tone::Power,
            fill: Fill::Zone(Effort::Power),
            slot: "888",
            ladder: Ladder::Medium,
            avg: Some(Metric::AvgPower),
        },
        ClimbHeart = 34 => Spec {
            title: "HEART BPM",
            symbol: Some(Symbol::Heart),
            metric: Metric::Heart,
            digits: Digits::Metric,
            tone: Tone::Heart,
            fill: Fill::Zone(Effort::Heart),
            slot: "188",
            ladder: Ladder::Medium,
            avg: Some(Metric::AvgHeart),
        },
        ClimbCad = 35 => Spec {
            title: "CAD RPM",
            symbol: None,
            metric: Metric::Cadence,
            digits: Digits::Metric,
            tone: Tone::Cadence,
            fill: Fill::None,
            slot: "188",
            ladder: Ladder::Medium,
            avg: Some(Metric::AvgCadence),
        },
        Altitude = 36 => Spec {
            title: "ALTITUDE M",
            symbol: Some(Symbol::Peak),
            metric: Metric::Altitude,
            digits: Digits::Metric,
            tone: Tone::Text,
            fill: Fill::None,
            slot: "8888",
            ladder: Ladder::Medium,
            avg: None,
        },
        Ascent = 37 => Spec {
            title: "ASCENT M",
            symbol: Some(Symbol::Up),
            metric: Metric::Ascent,
            digits: Digits::Upto(9_999),
            tone: Tone::Text,
            fill: Fill::None,
            slot: "8888",
            ladder: Ladder::Medium,
            avg: None,
        },
        ClimbDist = 38 => Spec {
            title: "LENGTH KM",
            symbol: Some(Symbol::Span),
            metric: Metric::ClimbDistance,
            digits: Digits::Km,
            tone: Tone::Text,
            fill: Fill::None,
            slot: "88.8",
            ladder: Ladder::Medium,
            avg: None,
        },
        ClimbElev = 39 => Spec {
            title: "HEIGHT M",
            symbol: Some(Symbol::Up),
            metric: Metric::ClimbGain,
            digits: Digits::Metric,
            tone: Tone::Text,
            fill: Fill::None,
            slot: "8888",
            ladder: Ladder::Medium,
            avg: None,
        },
        ToTop = 40 => Spec {
            title: "TO TOP KM",
            symbol: Some(Symbol::Flag),
            metric: Metric::ToTop,
            digits: Digits::Km,
            tone: Tone::Text,
            fill: Fill::None,
            slot: "88.8",
            ladder: Ladder::Medium,
            avg: None,
        },
        UpToGo = 41 => Spec {
            title: "TO TOP M",
            symbol: Some(Symbol::Peak),
            metric: Metric::UpToGo,
            digits: Digits::Metric,
            tone: Tone::Text,
            fill: Fill::None,
            slot: "8888",
            ladder: Ladder::Medium,
            avg: None,
        },
    }
}

#[derive(Clone, Copy)]
struct Look {
    digits: FaceRole,
    percent: FaceRole,
    symbol: bool,
    margins: Margins,
}

/// A field's margins: the page's gutter, or a tight left margin and the
/// box's right edge less the ink a glyph spills, so a long title keeps its
/// words beside a radar.
#[derive(Clone, Copy)]
enum Margins {
    Wide,
    Tight,
}

const fn looks(digits: FaceRole, percent: FaceRole) -> [Look; 5] {
    const fn look(digits: FaceRole, percent: FaceRole, symbol: bool, margins: Margins) -> Look {
        Look {
            digits,
            percent,
            symbol,
            margins,
        }
    }
    let small = LAYOUT.face.digits_small;
    [
        look(digits, percent, true, Margins::Wide),
        look(digits, percent, false, Margins::Wide),
        look(digits, percent, false, Margins::Tight),
        look(small, small, false, Margins::Wide),
        look(small, small, false, Margins::Tight),
    ]
}

const LARGE: [Look; 5] = looks(LAYOUT.face.digits, LAYOUT.face.digits_small);
const MEDIUM: [Look; 5] = looks(LAYOUT.face.digits_mid, LAYOUT.face.percent_mid);
const LEAST: Look = LARGE[LARGE.len() - 1];

impl Ladder {
    const fn looks(self) -> &'static [Look; 5] {
        match self {
            Self::Large => &LARGE,
            Self::Medium => &MEDIUM,
        }
    }

    /// The look whose height a field asks for: a large field grows with
    /// its grid, a medium one leaves the rest of the page to a chart.
    const fn asks(self) -> Look {
        match self {
            Self::Large => LEAST,
            Self::Medium => MEDIUM[0],
        }
    }

    /// The width every field of the ladder asks for, so fields that share
    /// a row or a column share it evenly and a grid's rules line up.
    fn width(self, at: &Scaled) -> usize {
        self.most(|spec| size(spec, LEAST, at).0)
    }

    /// The height every field of the ladder asks for, with or without an
    /// average, so the rows of a grid share its room evenly.
    fn height(self, at: &Scaled) -> usize {
        self.most(|spec| size(spec, self.asks(), at).1)
    }

    fn most(self, measure: impl Fn(&Spec) -> usize) -> usize {
        Field::ALL
            .iter()
            .map(|field| field.spec())
            .filter(|spec| spec.ladder == self)
            .map(measure)
            .max()
            .unwrap_or(0)
    }
}

/// The zone tag the field shows beside its title.
fn tag(zone: u8) -> Text<4> {
    let mut text = Text::new();
    let _ = write!(text, "Z{zone}");
    text
}

/// A number split from its trailing `%`.
fn split(text: &[u8]) -> (&[u8], bool) {
    match text.split_last() {
        Some((b'%', number)) => (number, true),
        _ => (text, false),
    }
}

/// An average as the corner shows it: `AVG 28.4`, `AVG --` before the ride
/// has one.
fn avg_text(metric: Metric, value: Option<i32>) -> Text<16> {
    let mut number = Text::<12>::new();
    metric.write(value, &mut number);
    let mut text = Text::new();
    let _ = write!(text, "AVG {}", number.as_str());
    text
}

/// The columns the widest average of `spec` takes, if it shows one.
fn avg_width(spec: &Spec, at: &Scaled) -> usize {
    let Some(metric) = spec.avg else {
        return 0;
    };
    let face = at.face(LAYOUT.face.tag);
    let (low, high) = metric.ends();
    [None, Some(low), Some(high), metric.turn()]
        .into_iter()
        .map(|value| face.fit_width(avg_text(metric, value).as_bytes()))
        .max()
        .unwrap_or(0)
}

/// The rows a field keeps clear above and below its average at least.
const AVG_CLEAR: usize = 1;

/// The baseline of the average between the title's baseline and the top
/// of the digits' capitals: `SPILL` under the title, closer only where the
/// box leaves less.
fn avg_base(title_base: usize, digits_top: usize, at: &Scaled) -> usize {
    let cap = usize::from(at.face(LAYOUT.face.tag).cap);
    let clear = (digits_top.saturating_sub(title_base + cap) / 2).min(SPILL);
    title_base + clear + cap
}

/// The rows a look of `spec` adds so its average clears the title above
/// and the digits' capitals below.
fn avg_room(spec: &Spec, look: Look, at: &Scaled) -> usize {
    if spec.avg.is_none() {
        return 0;
    }
    let cap = usize::from(at.face(LAYOUT.face.tag).cap);
    let above_digits = px(at, LAYOUT.space.gap) + usize::from(at.face(look.digits).top);
    (2 * AVG_CLEAR + cap).saturating_sub(above_digits)
}

/// The columns left of the words, and right of them.
fn insets(look: Look, at: &Scaled) -> (usize, usize) {
    let space = &LAYOUT.space;
    match look.margins {
        Margins::Wide => (px(at, space.gutter), px(at, space.gap)),
        Margins::Tight => (px(at, space.tight), SPILL),
    }
}

fn title_width(spec: &Spec, look: Look, at: &Scaled) -> usize {
    let tag_face = at.face(LAYOUT.face.tag);
    let symbol = match spec.symbol.filter(|_| look.symbol) {
        Some(symbol) => at.art.symbol(symbol).ink(0, 0).width() + px(at, LAYOUT.space.tight),
        None => 0,
    };
    let zone = match (spec.fill, look.margins) {
        (Fill::Zone(_), Margins::Wide) => px(at, LAYOUT.space.tight) + tag_face.fit_width(b"Z7"),
        _ => 0,
    };
    symbol + tag_face.fit_width(spec.title.as_bytes()) + zone
}

fn zone_beside_number(spec: &Spec, look: Look, at: &Scaled) -> usize {
    match (spec.fill, look.margins) {
        (Fill::Zone(_), Margins::Tight) => {
            px(at, LAYOUT.space.tight) + at.face(LAYOUT.face.tag).fit_width(b"Z7")
        }
        _ => 0,
    }
}

fn number_width(spec: &Spec, look: Look, at: &Scaled) -> usize {
    let width = |digits: FaceRole, text: &[u8]| {
        let (number, percent) = split(text);
        let sign = at.face(look.percent);
        at.face(digits).fit_width(number) + if percent { sign.fit_width(b"%") } else { 0 }
    };
    let slot = width(look.digits, spec.slot.as_bytes());
    let (low, high) = spec.metric.ends();
    [None, Some(low), Some(high), spec.metric.turn()]
        .into_iter()
        .map(|value| {
            let mut text = Text::<12>::new();
            spec.write(value, &mut text);
            width(LAYOUT.face.digits_small, text.as_bytes())
        })
        .fold(slot, usize::max)
        + zone_beside_number(spec, look, at)
}

/// The box `look` of `spec` needs: its width and height.
fn size(spec: &Spec, look: Look, at: &Scaled) -> (usize, usize) {
    let space = &LAYOUT.space;
    let digits = at.face(look.digits);
    let (left, right) = insets(look, at);
    let inner = title_width(spec, look, at)
        .max(number_width(spec, look, at))
        .max(avg_width(spec, at));
    let height = 2 * px(at, space.pad)
        + at.face(LAYOUT.face.tag).fit_height()
        + px(at, space.gap)
        + avg_room(spec, look, at)
        + digits.fit_height();
    (left + inner + right, height)
}

impl Tile for FieldTile {
    type Arg = Field;
    const NAME: &'static str = "field";

    fn reads(field: Field) -> Option<Reads> {
        Some(Reads::Metric(field.spec().metric))
    }

    fn forms(field: Field, at: &Scaled) -> Forms {
        let spec = field.spec();
        let shown = |shows: bool| u8::from(shows);
        forms(&[Form {
            width: spec.ladder.width(at) as u16,
            height: spec.ladder.height(at) as u16,
            shapes: shown(!matches!(spec.fill, Fill::None)) + shown(spec.symbol.is_some()),
            runs: 2
                + shown(matches!(spec.fill, Fill::Zone(_)))
                + shown(spec.percent())
                + shown(spec.avg.is_some()),
        }])
    }

    fn prepare(field: Field, placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        let spec = field.spec();
        let rect = placed.rect.rect();
        let look = spec
            .ladder
            .looks()
            .iter()
            .copied()
            .find(|&look| {
                let (width, height) = size(spec, look, at);
                width <= rect.width() && height <= rect.height()
            })
            .unwrap_or(LEAST);
        let theme = data.theme();
        let space = &LAYOUT.space;
        let (zone, filled) = match spec.fill {
            Fill::None => (None, None),
            Fill::Zone(effort) => {
                let zone = data.zone(effort);
                (zone, zone.and_then(|zone| theme.fill(effort.zones(), zone)))
            }
            Fill::Steep => (
                None,
                data.metric(spec.metric).map(|tenths| theme.steep(tenths)),
            ),
        };
        let ink = match filled {
            Some((fill, ink)) => {
                out.shape(Shape::Panel {
                    rect,
                    radius: 0,
                    color: fill,
                });
                ink
            }
            None => theme.tone(spec.tone),
        };
        let (left, right) = insets(look, at);
        let (left, right) = (rect.left + left, rect.right - right);
        let tag_face = at.face(LAYOUT.face.tag);
        let base = rect.top + px(at, space.pad) + tag_face.fit_height();
        let mut x = left;
        if let Some(symbol) = spec.symbol.filter(|_| look.symbol) {
            let icon = at.art.symbol(symbol);
            let ink_box = icon.ink(0, 0);
            let middle = base - tag_face.cap as usize / 2;
            out.shape(Shape::Icon {
                icon: StaticIcon(icon),
                left: x.saturating_sub(ink_box.left),
                top: middle.saturating_sub(ink_box.top + ink_box.height() / 2),
                color: ink,
            });
            x += ink_box.width() + px(at, space.tight);
        }
        let mut title_right = right;
        let mut number_right = right;
        let title = spec.title.as_bytes();
        let beside = tag_face.width(title) + px(at, space.tight);
        if let Some(zone) = zone.filter(|_| filled.is_some()) {
            let tag = tag(zone);
            let above = x + beside + tag_face.fit_width(tag.as_bytes()) <= right;
            let line = if above {
                base
            } else {
                rect.bottom - px(at, space.pad)
            };
            let run = out.fit(
                &[tag_face],
                tag.as_bytes(),
                right - x,
                right,
                line,
                Align::Right,
                ink,
            );
            let left_of = run.left.saturating_sub(px(at, space.tight));
            if above {
                title_right = left_of;
            } else {
                number_right = left_of;
            }
        }
        out.fit(
            &[tag_face],
            title,
            title_right.saturating_sub(x),
            x,
            base,
            Align::Left,
            ink,
        );
        if let Some(metric) = spec.avg {
            let text = avg_text(metric, data.metric(metric));
            let digits_top =
                rect.bottom - px(at, space.pad) - usize::from(at.face(look.digits).cap);
            out.fit(
                &[tag_face],
                text.as_bytes(),
                right - left,
                right,
                avg_base(base, digits_top, at),
                Align::Right,
                if filled.is_some() { ink } else { theme.sub },
            );
        }
        number(
            spec,
            look,
            at,
            data,
            (left, number_right, rect.bottom),
            ink,
            out,
        );
    }
}

/// The field's number at the bottom left, its `%` beside it. A number wider
/// than the look's slot takes the small digits where the box is too narrow.
fn number(
    spec: &Spec,
    look: Look,
    at: &Scaled,
    data: &dyn Data,
    (left, right, bottom): (usize, usize, usize),
    ink: u16,
    out: &mut Canvas,
) {
    let mut text = Text::<12>::new();
    spec.write(data.metric(spec.metric), &mut text);
    let (number, percent) = split(text.as_bytes());
    let small = at.face(LAYOUT.face.digits_small);
    let sign = at.face(look.percent);
    let percent_width = if percent { sign.fit_width(b"%") } else { 0 };
    let base = bottom - px(at, LAYOUT.space.pad);
    let faces = [at.face(look.digits), small];
    let width = (right - left).saturating_sub(percent_width);
    let run = out.fit(&faces, number, width, left, base, Align::Left, ink);
    if percent {
        let after = run.left + run.line.face().ink_width(run.line.text());
        out.fit(
            &[sign],
            b"%",
            right.saturating_sub(after),
            after,
            base,
            Align::Left,
            ink,
        );
    }
}
