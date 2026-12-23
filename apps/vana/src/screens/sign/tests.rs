use super::*;
use crate::screens::ride::ClimbLent;
use crate::screens::workout::{Page, View};
use std::vec::Vec;
use vana_draw::chrome::{BLACK, Shown};
use vana_draw::panels::ALL;
use vana_draw::{C606, Device};

fn turn(glyph: Glyph, metres: u32) -> Sign {
    Sign::Turn {
        glyph,
        distance: Distance::from_mm(metres * 1000),
    }
}

fn chip(glyph: Glyph, metres: u32) -> Sign {
    Sign::Chip {
        glyph,
        distance: Distance::from_mm(metres * 1000),
    }
}

fn off(metres: u32) -> Sign {
    Sign::OffCourse {
        back: Distance::from_mm(metres * 1000),
    }
}

fn signs() -> [Sign; 11] {
    [
        chip(Glyph::Right, 6_400),
        chip(Glyph::SharpLeft, 990),
        chip(Glyph::Finish, 999_000),
        turn(Glyph::Left, 120),
        turn(Glyph::UTurn, 990),
        turn(Glyph::Finish, 999_000),
        off(140),
        off(999_000),
        Sign::Arrived,
        Sign::TurnAround,
        Sign::ToStart {
            towards: 5,
            distance: Distance::from_mm(2_300_000),
        },
    ]
}

const FORMS: [SignForm; 2] = [SignForm::Banner, SignForm::Badge];

fn placed(sign: Sign, form: SignForm, radar: bool, device: &Device) -> Option<Placed> {
    place(sign, form, radar, device)
}

fn on_c606(sign: Sign, form: SignForm, radar: bool) -> Option<Placed> {
    placed(sign, form, radar, &C606)
}

fn width(sign: Sign, form: SignForm) -> usize {
    on_c606(sign, form, false).unwrap().rect().width()
}

#[test]
fn fitted_signs_are_as_wide_as_their_mockups() {
    assert_eq!(width(turn(Glyph::Right, 250), SignForm::Badge), 137);
    assert_eq!(width(turn(Glyph::Right, 40), SignForm::Badge), 118);
    assert_eq!(width(off(140), SignForm::Badge), 152);
}

#[test]
fn each_form_sits_where_its_mockup_draws_it() {
    let rect = |sign, form, radar| on_c606(sign, form, radar).unwrap().rect();
    let banner = rect(turn(Glyph::Left, 120), SignForm::Banner, false);
    assert_eq!(
        (banner.left, banner.top, banner.right, banner.bottom),
        (0, 22, 240, 104)
    );
    let paired = rect(off(140), SignForm::Banner, true);
    assert_eq!(
        (paired.left, paired.right),
        (28, 240),
        "the radar keeps its strip"
    );
    let badge = rect(turn(Glyph::Right, 250), SignForm::Badge, false);
    assert_eq!((badge.left, badge.top, badge.bottom), (8, 30, 90));
}

#[test]
fn a_paired_radar_moves_the_content_by_half_its_strip() {
    for device in ALL {
        let strip = crate::screens::ride::radar_columns(&device.scaled);
        let shift = strip.width() / 2;
        for sign in [turn(Glyph::Left, 120), off(140), Sign::Arrived] {
            let alone = place(sign, SignForm::Banner, false, device).unwrap();
            let paired = place(sign, SignForm::Banner, true, device).unwrap();
            assert_eq!(paired.glyph_at.0, alone.glyph_at.0 + shift);
            let lefts = |placed: &Placed| placed.lines.iter().map(|l| l.left).collect::<Vec<_>>();
            let shifted: Vec<_> = lefts(&alone).iter().map(|x| x + shift).collect();
            assert_eq!(lefts(&paired), shifted, "{:?}", device.scaled);
            assert_eq!(paired.rect().left, strip.right, "beside the strip");
        }
    }
}

#[test]
fn beside_a_radar_the_badge_keeps_8_units_from_the_map_s_edge() {
    for device in ALL {
        let map = crate::screens::ride::radar_columns(&device.scaled).right;
        let what = |sign| std::format!("{sign:?} on {:?}", device.scaled);
        for sign in [turn(Glyph::Right, 250), off(140), Sign::Arrived] {
            let alone = place(sign, SignForm::Badge, false, device).unwrap();
            let paired = place(sign, SignForm::Badge, true, device).unwrap();
            let inset = device.scaled.unit(8);
            assert_eq!(alone.rect().left, inset, "{}", what(sign));
            assert_eq!(paired.rect().left, map + inset, "{}", what(sign));
            assert_eq!(
                paired.rect().width(),
                alone.rect().width(),
                "{}",
                what(sign)
            );
            assert_eq!(paired.glyph_at.0, alone.glyph_at.0 + map, "{}", what(sign));
        }
    }
}

#[test]
fn every_sign_s_ink_stays_inside_it_on_every_panel() {
    for device in ALL {
        for radar in [false, true] {
            for form in FORMS {
                for sign in signs() {
                    let Some(placed) = placed(sign, form, radar, device) else {
                        continue;
                    };
                    let what =
                        std::format!("{sign:?} {form:?} radar {radar} on {:?}", device.scaled);
                    let (bounds, spot) = (placed.rect(), placed.spot);
                    assert!(
                        contains(spot.fill, bounds),
                        "{what}: {bounds:?} leaves {spot:?}"
                    );
                    let (left, top) = placed.glyph_at;
                    let fill = placed.fill_rect().0;
                    if let Some(glyph) = placed.glyph.map(|glyph| glyph.ink(left, top)) {
                        assert!(
                            contains(fill, glyph),
                            "{what}: glyph {glyph:?} leaves {fill:?}"
                        );
                    }
                    for label in &placed.lines {
                        let ink = Rect {
                            left: label.left,
                            top: label.top,
                            right: label.columns().end,
                            bottom: label.bottom(),
                        };
                        assert!(contains(bounds, ink), "{what}: {ink:?} leaves {bounds:?}");
                    }
                }
            }
        }
    }
}

fn contains(outer: Rect, inner: Rect) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && inner.right <= outer.right
        && inner.bottom <= outer.bottom
}

#[test]
fn no_sign_shows_nothing() {
    assert!(on_c606(Sign::None, SignForm::Banner, false).is_none());
}

#[test]
fn the_data_pages_show_a_banner_and_only_main_the_chip() {
    let at_rest = chip(Glyph::Right, 900);
    let banner = turn(Glyph::Right, 120);
    let to_start = Sign::ToStart {
        towards: 0,
        distance: Distance::from_mm(2_300_000),
    };
    assert_eq!(form(RidePage::Main, at_rest), Some(SignForm::Chip));
    assert_eq!(form(RidePage::Main, to_start), Some(SignForm::Chip));
    assert_eq!(form(RidePage::Climb, to_start), None);
    assert_eq!(
        form(RidePage::Map, to_start),
        None,
        "the map rings the start"
    );
    for page in [RidePage::Main, RidePage::Climb] {
        assert_eq!(form(page, banner), Some(SignForm::Banner), "{page:?}");
        assert_eq!(form(page, off(80)), Some(SignForm::Banner), "{page:?}");
        // ROUTE COMPLETE is a note; only the map badge marks the arrival.
        assert_eq!(form(page, Sign::Arrived), None, "{page:?}");
        assert_eq!(form(page, Sign::None), None, "{page:?}");
    }
    assert_eq!(form(RidePage::Climb, at_rest), None);
    for sign in [at_rest, banner, off(80), Sign::Arrived, Sign::TurnAround] {
        assert_eq!(form(RidePage::Map, sign), Some(SignForm::Badge), "{sign:?}");
    }
    assert_eq!(form(RidePage::Map, Sign::None), None);
}

#[test]
fn painted_signs_match_the_per_pixel_reference() {
    let under = |x: usize, y: usize| if (x + y) % 7 < 3 { RAISED } else { BLACK };
    for device in ALL {
        let panel = device.scaled.panel;
        for sign in signs() {
            for form in FORMS {
                for radar in [false, true] {
                    let Some(placed) = placed(sign, form, radar, device) else {
                        continue;
                    };
                    for y in 0..panel.height {
                        let mut pixels: Vec<u16> = (0..panel.width).map(|x| under(x, y)).collect();
                        placed.paint(&mut Row::new(y, &mut pixels));
                        for (x, &painted) in pixels.iter().enumerate() {
                            let under = Shown(under(x, y));
                            let want = placed.pixel(x, y, under).unwrap_or(under).0;
                            assert_eq!(
                                painted, want,
                                "{sign:?} {form:?} radar {radar} on {:?} at ({x}, {y})",
                                device.scaled
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn turn_around_is_an_amber_u_turn_whose_words_stay_inside_it() {
    for page in [RidePage::Main, RidePage::Climb] {
        assert_eq!(
            form(page, Sign::TurnAround),
            Some(SignForm::Banner),
            "{page:?}"
        );
    }
    for form in [SignForm::Banner, SignForm::Badge] {
        for radar in [false, true] {
            let placed = on_c606(Sign::TurnAround, form, radar).unwrap();
            let bounds = placed.rect();
            assert!(
                bounds.right <= chrome::WIDTH,
                "{form:?} radar {radar}: {bounds:?}"
            );
            let inked =
                |x: usize, y: usize| placed.pixel(x, y, Shown(BLACK)) != Some(Shown(OFF_FILL));
            let edge = bounds.right - 8;
            let words_left = bounds.left + 50;
            for y in bounds.top + 4..bounds.bottom - 4 {
                for x in edge..bounds.right - placed.spot.radius {
                    assert!(!inked(x, y), "{form:?} radar {radar}: ink at ({x}, {y})");
                }
            }
            let rows: Vec<usize> = (bounds.top..bounds.bottom)
                .filter(|&y| (words_left..edge).any(|x| inked(x, y)))
                .collect();
            assert!(rows.len() > 30, "{form:?}: two lines of words, {rows:?}");
        }
    }
}

#[test]
fn every_ride_page_keeps_its_layout_under_a_sign_on_every_panel() {
    for device in ALL {
        for radar in [false, true] {
            for page in [RidePage::Main, RidePage::Climb, RidePage::Map] {
                for sign in signs() {
                    let mut view = View::new(Page::Ride, 0, None);
                    view.device = device;
                    view.ride_page = page;
                    view.course = true;
                    view.nav = sign;
                    view.radar_paired = radar;
                    match page {
                        RidePage::Climb => view.show_climb(ClimbLent::NONE),
                        RidePage::Map => view.show_map(None),
                        _ => {}
                    }
                    view.compose_main();
                    view.prepare().check_layout();
                }
            }
        }
    }
}

#[test]
fn the_way_to_a_start_is_a_chip_whose_words_and_arrow_stay_inside_it() {
    let sign = Sign::ToStart {
        towards: 5,
        distance: Distance::from_mm(2_300_000),
    };
    for device in ALL {
        assert!(place(sign, SignForm::Banner, false, device).is_none());
        let at = &device.scaled;
        let chip = Rect {
            left: at.unit(8),
            top: at.unit(22),
            right: at.unit(8) + chip_width(at),
            bottom: at.unit(22) + at.unit(crate::compose::tiles::chip::CHIP_UNITS),
        };
        let placed = place_chip(sign, chip, device).expect("a chip");
        let bounds = placed.rect();
        assert!(placed.glyph.is_none() && placed.pointer == Some(5));
        assert!(
            contains(chip, bounds),
            "{bounds:?} leaves the chip's box {chip:?} on {:?}",
            device.scaled
        );
        for label in &placed.lines {
            let ink = Rect {
                left: label.left,
                top: label.top,
                right: label.columns().end,
                bottom: label.bottom(),
            };
            assert!(
                contains(bounds, ink),
                "{ink:?} leaves {bounds:?} on {:?}",
                device.scaled
            );
        }
    }
}
