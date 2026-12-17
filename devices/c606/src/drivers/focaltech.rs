//! Touch reports from a controller at I2C `0x38`, read with the public
//! FocalTech FT6x36 register map. Stock's identity probe at this address is
//! recovered; its coordinate decode is not, so `PANEL` stays a candidate until
//! raw points are checked against the panel on hardware.
use device_api::input::Point;

use crate::drivers::input::Report;

pub const ADDRESS: u8 = 0x38;
/// Stock's probe order: vendor id, device mode, firmware version, then `af`.
pub const PROBE_REGISTERS: [u8; 4] = [0xa8, 0x00, 0xa6, 0xaf];
/// TD_STATUS, then the first point's XH, XL, YH and YL.
pub const POINT_REGISTER: u8 = 0x02;
pub const POINT_BYTES: usize = 5;

const PANEL_WIDTH: u16 = 240;
const PANEL_HEIGHT: u16 = 320;

/// The probe's four register values, in `PROBE_REGISTERS` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub vendor: u8,
    pub mode: u8,
    pub firmware: u8,
    pub af: u8,
}

impl Identity {
    pub fn from_probe(values: [u8; 4]) -> Self {
        Self {
            vendor: values[0],
            mode: values[1],
            firmware: values[2],
            af: values[3],
        }
    }
}

/// How a controller point lands on the 240×320 panel: the controller's own
/// extent, then an optional axis swap and mirrors, then a scale to the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub raw_width: u16,
    pub raw_height: u16,
    pub swap_xy: bool,
    pub mirror_x: bool,
    pub mirror_y: bool,
}

/// A controller that reports in panel pixels, as the `0x5a` controller does.
pub const PANEL: Mapping = Mapping {
    raw_width: PANEL_WIDTH,
    raw_height: PANEL_HEIGHT,
    swap_xy: false,
    mirror_x: false,
    mirror_y: false,
};

impl Mapping {
    /// `None` for a point outside the controller's extent.
    pub fn point(self, x: u16, y: u16) -> Option<Point> {
        if x >= self.raw_width || y >= self.raw_height {
            return None;
        }
        let (mut x, mut y, width, height) = if self.swap_xy {
            (y, x, self.raw_height, self.raw_width)
        } else {
            (x, y, self.raw_width, self.raw_height)
        };
        if self.mirror_x {
            x = width - 1 - x;
        }
        if self.mirror_y {
            y = height - 1 - y;
        }
        Some(Point {
            x: scale(x, width, PANEL_WIDTH),
            y: scale(y, height, PANEL_HEIGHT),
        })
    }
}

/// `value < from`, so the result is below `to`.
fn scale(value: u16, from: u16, to: u16) -> u16 {
    if from == to {
        return value;
    }
    (u32::from(value) * u32::from(to) / u32::from(from)) as u16
}

/// Five bytes from `POINT_REGISTER`. Like the `0x5a` decoder, reject
/// multi-finger, malformed and out-of-panel reports.
pub fn decode(data: [u8; POINT_BYTES], mapping: Mapping) -> Report {
    match data[0] & 0x0f {
        0 => return Report::Release,
        1 => {}
        _ => return Report::Invalid,
    }
    // Event flag: 0 press down, 1 lift up, 2 contact, 3 no event.
    match data[1] >> 6 {
        1 => return Report::Release,
        3 => return Report::Invalid,
        _ => {}
    }
    if data[3] >> 4 == 0x0f {
        return Report::Invalid;
    }
    let x = (u16::from(data[1] & 0x0f) << 8) | u16::from(data[2]);
    let y = (u16::from(data[3] & 0x0f) << 8) | u16::from(data[4]);
    mapping.point(x, y).map_or(Report::Invalid, Report::Press)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(points: u8, event: u8, id: u8, x: u16, y: u16) -> [u8; POINT_BYTES] {
        [
            points,
            (event << 6) | (x >> 8) as u8,
            x as u8,
            (id << 4) | (y >> 8) as u8,
            y as u8,
        ]
    }

    #[test]
    fn identity_keeps_probe_order() {
        assert_eq!(
            Identity::from_probe([0x11, 0x00, 0x09, 0x01]),
            Identity {
                vendor: 0x11,
                mode: 0x00,
                firmware: 0x09,
                af: 0x01,
            }
        );
    }

    #[test]
    fn no_points_is_a_release() {
        assert_eq!(decode([0; POINT_BYTES], PANEL), Report::Release);
        assert_eq!(decode(report(0, 2, 0, 10, 10), PANEL), Report::Release);
    }

    #[test]
    fn one_point_presses_on_down_and_contact() {
        assert_eq!(
            decode(report(1, 0, 0, 120, 160), PANEL),
            Report::Press(Point { x: 120, y: 160 })
        );
        assert_eq!(
            decode(report(1, 2, 3, 239, 319), PANEL),
            Report::Press(Point { x: 239, y: 319 })
        );
        assert_eq!(
            decode(report(1, 2, 0, 0, 0), PANEL),
            Report::Press(Point { x: 0, y: 0 })
        );
    }

    #[test]
    fn reserved_status_bits_are_ignored() {
        assert_eq!(
            decode(report(0x31, 2, 0, 5, 6), PANEL),
            Report::Press(Point { x: 5, y: 6 })
        );
    }

    #[test]
    fn lift_up_is_a_release_and_no_event_says_nothing() {
        assert_eq!(decode(report(1, 1, 0, 120, 160), PANEL), Report::Release);
        assert_eq!(decode(report(1, 3, 0, 120, 160), PANEL), Report::Invalid);
    }

    #[test]
    fn two_points_and_bad_reports_are_rejected() {
        for data in [
            report(2, 2, 0, 10, 10),
            report(0x0f, 2, 0, 10, 10),
            [0xff; POINT_BYTES],
            report(1, 2, 0x0f, 10, 10),
        ] {
            assert_eq!(decode(data, PANEL), Report::Invalid, "{data:02x?}");
        }
    }

    #[test]
    fn out_of_panel_points_are_rejected() {
        for (x, y) in [(240, 0), (0, 320), (0xfff, 0xfff), (240, 320)] {
            assert_eq!(decode(report(1, 2, 0, x, y), PANEL), Report::Invalid);
        }
    }

    #[test]
    fn swapped_and_mirrored_axes_land_on_the_panel() {
        let landscape = Mapping {
            raw_width: 320,
            raw_height: 240,
            swap_xy: true,
            mirror_x: false,
            mirror_y: false,
        };
        assert_eq!(landscape.point(300, 10), Some(Point { x: 10, y: 300 }));
        assert_eq!(landscape.point(10, 240), None);
        let mirrored = Mapping {
            mirror_x: true,
            mirror_y: true,
            ..PANEL
        };
        assert_eq!(mirrored.point(0, 0), Some(Point { x: 239, y: 319 }));
        assert_eq!(mirrored.point(239, 319), Some(Point { x: 0, y: 0 }));
        assert_eq!(mirrored.point(240, 0), None);
    }

    #[test]
    fn a_larger_controller_extent_scales_into_the_panel() {
        let doubled = Mapping {
            raw_width: 480,
            raw_height: 640,
            ..PANEL
        };
        assert_eq!(doubled.point(0, 0), Some(Point { x: 0, y: 0 }));
        assert_eq!(doubled.point(240, 320), Some(Point { x: 120, y: 160 }));
        assert_eq!(doubled.point(479, 639), Some(Point { x: 239, y: 319 }));
        assert_eq!(doubled.point(480, 0), None);
        assert_eq!(
            decode(report(1, 2, 0, 479, 639), doubled),
            Report::Press(Point { x: 239, y: 319 })
        );
    }
}
