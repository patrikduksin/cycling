use firmware_shell::rendering::font::Face;
use firmware_shell::rendering::record::{Font, Painted};
use firmware_shell::rendering::text::glyph as dots;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// A glyph placed on the panel: its cell's left edge and its line's top.
#[derive(Clone, Copy)]
pub struct Drawn {
    pub character: u8,
    pub x: usize,
    pub y: usize,
    pub font: Font,
    pub color: u16,
}

impl Drawn {
    fn key(&self) -> (usize, usize, u8, usize, u16) {
        (
            self.x,
            self.y,
            self.character,
            font_key(self.font),
            self.color,
        )
    }
}

fn font_key(font: Font) -> usize {
    match font {
        Font::Dots(scale) => scale,
        Font::Face(face) => std::ptr::from_ref(face) as usize,
    }
}

pub(crate) fn on_panel(painted: Vec<Painted>, base: &[u16], width: usize) -> Vec<Drawn> {
    let start = base.as_ptr() as usize;
    painted
        .into_iter()
        .filter_map(|glyph| {
            let index = glyph.row.checked_sub(start)? / size_of::<u16>();
            let (y, x) = (index / width, index % width + glyph.column);
            (index < base.len() && x < width).then_some(Drawn {
                character: glyph.character,
                x,
                y,
                font: glyph.font,
                color: glyph.color,
            })
        })
        .collect()
}

pub(crate) fn replace_repainted(glyphs: &mut Vec<Drawn>, repainted: &[bool], placed: Vec<Drawn>) {
    glyphs.retain(|glyph| !repainted[glyph.y]);
    for glyph in placed {
        if !glyphs.iter().any(|kept| kept.key() == glyph.key()) {
            glyphs.push(glyph);
        }
    }
}

pub struct Frame<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: &'a [u16],
    pub glyphs: &'a [Drawn],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRun {
    pub text: String,
    pub x: usize,
    pub y: usize,
    /// The 5x7 scale, or for anti-aliased text the 5x7 scale of about the
    /// same capital height.
    pub scale: usize,
    pub color: u16,
    /// Drawn in an anti-aliased face rather than the 5x7 font.
    pub smooth: bool,
}

/// A face glyph's fully covered and uncovered box pixels, from its pen
/// position and line top.
struct Ink {
    solid: Vec<(i32, i32)>,
    clear: Vec<(i32, i32)>,
}

fn ink(face: &'static Face, character: u8) -> &'static Ink {
    type Inks = HashMap<(usize, u8), &'static Ink>;
    static INKS: OnceLock<Mutex<Inks>> = OnceLock::new();
    let mut inks = INKS.get_or_init(Default::default).lock().expect("inks");
    let key = (std::ptr::from_ref(face) as usize, character);
    inks.entry(key).or_insert_with(|| {
        let glyph = face.glyph(character);
        let (left, top) = (i32::from(glyph.x), i32::from(glyph.y));
        let (solid, clear) = (0..i32::from(glyph.h))
            .flat_map(|y| (0..i32::from(glyph.w)).map(move |x| (left + x, top + y)))
            .map(|(x, y)| ((x, y), face.coverage(character, x, y)))
            .filter(|&(_, coverage)| coverage == 0 || coverage == 15)
            .partition::<Vec<_>, _>(|&(_, coverage)| coverage == 15);
        let at = |pixels: Vec<((i32, i32), u8)>| pixels.into_iter().map(|(at, _)| at).collect();
        Box::leak(Box::new(Ink {
            solid: at(solid),
            clear: at(clear),
        }))
    })
}

impl<'a> Frame<'a> {
    /// Every text run on screen, top-to-bottom then left-to-right.
    pub fn read(&self) -> Vec<TextRun> {
        let mut glyphs: Vec<Drawn> = self
            .glyphs
            .iter()
            .copied()
            .filter(|glyph| self.shows(glyph))
            .collect();
        let mut runs = self.group(&mut glyphs);
        runs.sort_by_key(|run| (run.y, run.x));
        runs
    }

    /// Runs containing `needle` (exact substring of a run's text).
    pub fn find(&self, needle: &str) -> Vec<TextRun> {
        let mut runs = self.read();
        runs.retain(|run| run.text.contains(needle));
        runs
    }

    pub fn contains(&self, needle: &str) -> bool {
        !self.find(needle).is_empty()
    }

    /// All run texts joined with '\n' in reading order, for logs/reports.
    pub fn text(&self) -> String {
        let texts: Vec<String> = self.read().into_iter().map(|run| run.text).collect();
        texts.join("\n")
    }

    fn at(&self, x: i64, y: i64) -> Option<u16> {
        let (x, y) = (usize::try_from(x).ok()?, usize::try_from(y).ok()?);
        (x < self.width && y < self.height).then(|| self.pixels[y * self.width + x])
    }

    fn shows(&self, glyph: &Drawn) -> bool {
        match glyph.font {
            Font::Dots(scale) => self.shows_every_dot(glyph, scale as i64),
            Font::Face(face) => self.shows_every_solid(glyph, ink(face, glyph.character)),
        }
    }

    fn shows_every_dot(&self, glyph: &Drawn, scale: i64) -> bool {
        let (x, y) = (glyph.x as i64, glyph.y as i64);
        let rows = dots(glyph.character);
        rows.iter().any(|&row| row != 0)
            && (0..7).all(|dy| {
                (0..5).all(|dx| {
                    let lit = rows[dy as usize] >> (4 - dx) & 1 == 1;
                    let at = self.at(x + dx * scale, y + dy * scale);
                    at.is_some() && (at == Some(glyph.color)) == lit
                })
            })
    }

    /// Every solid pixel in the glyph's colour, and, so a panel filled in that
    /// colour does not read as text, an uncovered one in another.
    fn shows_every_solid(&self, glyph: &Drawn, ink: &Ink) -> bool {
        let (x, y) = (glyph.x as i64, glyph.y as i64);
        let shown = |&(dx, dy): &(i32, i32)| {
            self.at(x + i64::from(dx), y + i64::from(dy)) == Some(glyph.color)
        };
        !ink.solid.is_empty()
            && ink.solid.iter().all(shown)
            && (ink.clear.is_empty() || !ink.clear.iter().all(shown))
    }

    fn cell_blank(&self, x: usize, y: usize, s: usize, color: u16) -> bool {
        let right = (x + 6 * s).min(self.width);
        (y..(y + 7 * s).min(self.height))
            .all(|row| (x..right).all(|col| self.pixels[row * self.width + col] != color))
    }

    fn group(&self, glyphs: &mut [Drawn]) -> Vec<TextRun> {
        glyphs.sort_by_key(|g| (g.y, font_key(g.font), g.color, g.x));
        let mut runs: Vec<TextRun> = Vec::new();
        let mut last: Option<Drawn> = None;
        for &glyph in glyphs.iter() {
            let character = match glyph.character {
                0xb7 => '·',
                byte => byte as char,
            };
            if let (Some(previous), Some(run)) = (last, runs.last_mut()) {
                let same = (previous.y, font_key(previous.font), previous.color)
                    == (glyph.y, font_key(glyph.font), glyph.color);
                let step = glyph.x.wrapping_sub(previous.x);
                match glyph.font {
                    Font::Face(face) if same => {
                        let space = usize::from(face.glyph(b' ').advance);
                        let advance = usize::from(face.glyph(previous.character).advance);
                        let gap = step.wrapping_sub(advance);
                        if gap == 0 || gap == space || gap == 2 * space {
                            for _ in 0..gap / space.max(1) {
                                run.text.push(' ');
                            }
                            run.text.push(character);
                            last = Some(glyph);
                            continue;
                        }
                    }
                    Font::Dots(s) if same => {
                        let spaced = step == 12 * s
                            && self.cell_blank(previous.x + 6 * s, glyph.y, s, glyph.color);
                        if step == 6 * s || spaced {
                            if spaced {
                                run.text.push(' ');
                            }
                            run.text.push(character);
                            last = Some(glyph);
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            let (scale, smooth) = match glyph.font {
                Font::Face(face) => ((usize::from(face.cap) / 7).max(1), true),
                Font::Dots(scale) => (scale, false),
            };
            runs.push(TextRun {
                text: character.to_string(),
                x: glyph.x,
                y: glyph.y,
                scale,
                color: glyph.color,
                smooth,
            });
            last = Some(glyph);
        }
        runs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use firmware_shell::rendering::font::{Align, CAPTION, LARGE, Label, Line};
    use firmware_shell::rendering::record;
    use firmware_shell::rendering::row::Row;

    const W: usize = 120;
    const H: usize = 60;
    const WHITE: u16 = 0xffff;
    const CYAN: u16 = 0x07ff;

    fn painted(pixels: &mut [u16], glyphs: &mut Vec<Drawn>, paint: impl Fn(&mut Row)) {
        record::keep_glyphs();
        record::take_glyphs();
        for (y, row) in pixels.as_chunks_mut::<W>().0.iter_mut().enumerate() {
            paint(&mut Row::new(y, row));
        }
        let placed = on_panel(record::take_glyphs(), pixels, W);
        replace_repainted(glyphs, &[true; H], placed);
    }

    fn runs(pixels: &[u16], glyphs: &[Drawn]) -> Vec<(String, usize, usize, bool)> {
        let frame = Frame {
            width: W,
            height: H,
            pixels,
            glyphs,
        };
        frame
            .read()
            .into_iter()
            .map(|run| (run.text, run.x, run.y, run.smooth))
            .collect()
    }

    fn screen(row: &mut Row) {
        row.fill(0);
        row.text(4, 2, 2, b"AVG W", CYAN);
        let value = Line::<24>::new(&LARGE, b"250");
        Label::new(value, 4, 20, Align::Left, WHITE).paint(row);
        let unit = Line::<24>::new(&CAPTION, b"km/h");
        Label::new(unit, 70, 30, Align::Left, WHITE).paint(row);
    }

    #[test]
    fn reads_the_text_the_paints_placed() {
        let (mut pixels, mut glyphs) = (vec![0; W * H], Vec::new());
        painted(&mut pixels, &mut glyphs, screen);
        assert_eq!(
            runs(&pixels, &glyphs),
            [
                ("AVG W".into(), 4, 2, false),
                ("250".into(), 4, 20, true),
                ("KM/H".into(), 70, 30, true),
            ]
        );
    }

    #[test]
    fn glyphs_a_later_paint_covers_do_not_read() {
        let (mut pixels, mut glyphs) = (vec![0; W * H], Vec::new());
        painted(&mut pixels, &mut glyphs, |row| {
            screen(row);
            row.span(0..40, 0x1234);
        });
        assert_eq!(
            runs(&pixels, &glyphs),
            [
                ("W".into(), 52, 2, false),
                ("0".into(), 64, 20, true),
                ("KM/H".into(), 70, 30, true),
            ]
        );
    }

    #[test]
    fn a_row_painted_without_its_text_forgets_it() {
        let (mut pixels, mut glyphs) = (vec![0; W * H], Vec::new());
        painted(&mut pixels, &mut glyphs, screen);
        painted(&mut pixels, &mut glyphs, |row| row.fill(0));
        assert!(runs(&pixels, &glyphs).is_empty());
    }
}
