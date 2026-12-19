//! The way to a course's start before the rider joins it: how far in a
//! straight line, and which way from where the rider is heading.
use super::Point;
use super::nav::Distance;
use crate::ride::geo::{TURN, distance, east_per_e7, metres};
use libm::atan2f;

/// Nearer than this the rider is at the start, and nothing points to it.
pub const NEAR_M: f32 = 100.0;
/// The arrow turns in this many steps a turn, so a heading that wavers by a
/// few degrees does not draw it again.
pub const STEPS: u16 = 32;

/// How far the start is and which way, in `STEPS`ths of a turn clockwise
/// from the rider's heading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ToStart {
    pub towards: u8,
    pub distance: Distance,
}

impl From<ToStart> for super::nav::Sign {
    fn from(to: ToStart) -> Self {
        Self::ToStart {
            towards: to.towards,
            distance: to.distance,
        }
    }
}

/// The way from `here` to `start`, metres east and north in the ride's
/// frame, relative to `heading` (4096ths of a turn clockwise from north,
/// north without one); none within `NEAR_M`.
pub fn to_start(here: (f32, f32), heading: Option<u16>, start: (f32, f32)) -> Option<ToStart> {
    let metres = distance(here, start);
    if metres.is_nan() || metres <= NEAR_M {
        return None;
    }
    let relative =
        (bearing(start.0 - here.0, start.1 - here.1) + TURN - heading.unwrap_or(0) % TURN) % TURN;
    let step = TURN / STEPS;
    Some(ToStart {
        towards: (((relative + step / 2) / step) % STEPS) as u8,
        distance: Distance::from_mm((metres * 1000.0) as u32),
    })
}

/// Metres from `from` to `to` and the bearing, in 4096ths of a turn
/// clockwise from north.
pub fn between(from: Point, to: Point) -> (f32, u16) {
    let (east, north) = metres(from.into(), to.into(), east_per_e7(from.lat_e7));
    (distance((0.0, 0.0), (east, north)), bearing(east, north))
}

/// The compass point of `bearing`: N, NE, E and so on.
pub fn compass(bearing: u16) -> &'static str {
    const POINTS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    let eighth = TURN / 8;
    POINTS[usize::from((bearing % TURN + eighth / 2) / eighth) % POINTS.len()]
}

fn bearing(east: f32, north: f32) -> u16 {
    let turns = atan2f(east, north) / (2.0 * core::f32::consts::PI);
    let units = (turns * f32::from(TURN)) as i32;
    units.rem_euclid(i32::from(TURN)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_ahead_points_up_and_behind_points_down() {
        let ahead = to_start((0.0, 0.0), Some(0), (0.0, 2_300.0)).unwrap();
        assert_eq!(ahead.towards, 0);
        assert_eq!(std::format!("{}", ahead.distance), "2.3");
        let behind = to_start((0.0, 0.0), Some(0), (0.0, -500.0)).unwrap();
        assert_eq!(behind.towards, 16);
        assert_eq!(std::format!("{}", behind.distance), "500");
    }

    #[test]
    fn the_arrow_turns_with_the_heading() {
        // The start lies due east; heading east it is ahead, heading north
        // it is a quarter turn right, heading south a quarter turn left.
        let east = (1_000.0, 0.0);
        let towards = |heading| to_start((0.0, 0.0), Some(heading), east).unwrap().towards;
        assert_eq!(towards(TURN / 4), 0);
        assert_eq!(towards(0), 8);
        assert_eq!(towards(TURN / 2), 24);
        // Without a heading, north is up.
        assert_eq!(to_start((0.0, 0.0), None, east).unwrap().towards, 8);
    }

    #[test]
    fn nothing_points_within_a_hundred_metres() {
        assert_eq!(to_start((0.0, 0.0), Some(0), (0.0, 99.0)), None);
        assert_eq!(to_start((0.0, 0.0), Some(0), (60.0, 80.0)), None);
        assert!(to_start((0.0, 0.0), Some(0), (0.0, 101.0)).is_some());
    }

    #[test]
    fn a_start_reads_its_distance_and_compass_point() {
        let here = Point::new(-334_500_000, -706_500_000).unwrap();
        let north_east = Point::new(-334_400_000, -706_380_000).unwrap();
        let (metres, bearing) = between(here, north_east);
        assert!((1_500.0..1_700.0).contains(&metres), "{metres}");
        assert_eq!(compass(bearing), "NE");
        assert_eq!(compass(0), "N");
        assert_eq!(compass(TURN - 10), "N");
        assert_eq!(compass(3 * TURN / 4), "W");
    }
}
