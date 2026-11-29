//! The six digits a pairing phone shows too, large and centred, so the
//! rider can compare them with the iPhone's at arm's length.
use crate::compose::data::Data;
use crate::compose::solve::Placed;
use crate::compose::tile::{Form, Forms, Tile, forms};
use crate::screens::canvas::Canvas;
use crate::screens::chrome::Align;
use crate::screens::phone::Shown;
use crate::screens::scaled::Scaled;
use crate::screens::theme::LAYOUT;
use crate::screens::workout::Text;
use core::fmt::Write;

pub struct DigitsTile;

/// The widest six digits the face draws.
const WIDEST: &[u8] = b"888888";

impl Tile for DigitsTile {
    type Arg = ();
    const NAME: &'static str = "digits";

    fn forms((): (), at: &Scaled) -> Forms {
        let face = at.face(LAYOUT.face.digits);
        forms(&[Form {
            width: face.fit_width(WIDEST) as u16,
            height: face.fit_height() as u16,
            shapes: 0,
            runs: 1,
        }])
    }

    fn prepare((): (), placed: &Placed, at: &Scaled, data: &dyn Data, out: &mut Canvas) {
        let Some(Shown::Digits(digits)) = data.phone() else {
            return;
        };
        let mut text = Text::<8>::new();
        let _ = write!(text, "{digits:06}");
        let rect = placed.rect.rect();
        out.fit(
            &[at.face(LAYOUT.face.digits)],
            text.as_bytes(),
            rect.width(),
            rect.left + rect.width() / 2,
            rect.bottom,
            Align::Center,
            data.theme().text,
        );
    }
}
