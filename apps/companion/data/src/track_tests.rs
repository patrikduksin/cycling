use super::fit::{decode, Record};
use super::track::{Ride, BUCKETS, ROUTE_POINTS};

/// VANA's `record` and `session` definitions (`apps/vana-domain/src/ride/fit.rs`).
pub const RECORD: &[(u8, u8, u8)] = &[
    (253, 4, 0x86),
    (0, 4, 0x85),
    (1, 4, 0x85),
    (5, 4, 0x86),
    (6, 2, 0x84),
    (3, 1, 0x02),
    (4, 1, 0x02),
    (7, 2, 0x84),
    (9, 2, 0x83),
    (2, 2, 0x84),
    (78, 4, 0x86),
];
pub const SESSION: &[(u8, u8, u8)] = &[
    (253, 4, 0x86),
    (254, 2, 0x84),
    (0, 1, 0x00),
    (1, 1, 0x00),
    (2, 4, 0x86),
    (3, 4, 0x85),
    (4, 4, 0x85),
    (5, 1, 0x00),
    (6, 1, 0x00),
    (7, 4, 0x86),
    (8, 4, 0x86),
    (9, 4, 0x86),
    (11, 2, 0x84),
    (14, 2, 0x84),
    (15, 2, 0x84),
    (16, 1, 0x02),
    (17, 1, 0x02),
    (18, 1, 0x02),
    (20, 2, 0x84),
    (21, 2, 0x84),
    (22, 2, 0x84),
    (23, 2, 0x84),
    (25, 2, 0x84),
    (26, 2, 0x84),
    (28, 1, 0x00),
    (34, 2, 0x84),
];

/// 2026-11-24 06:12:00 UTC in FIT seconds.
pub const START: u32 = 1_795_500_720 - 631_065_600;

/// A FIT file built record by record, as a writer would.
#[derive(Default)]
pub struct Fit {
    body: Vec<u8>,
}

fn invalid(base: u8) -> i64 {
    match base {
        0x00 | 0x02 => 0xff,
        0x83 => 0x7fff,
        0x84 => 0xffff,
        0x85 => 0x7fff_ffff,
        0x86 => 0xffff_ffff,
        _ => 0,
    }
}

pub fn semicircles(degrees: f64) -> i64 {
    (degrees * 2_147_483_648.0 / 180.0) as i64
}

impl Fit {
    pub fn define(&mut self, local: u8, global: u16, big: bool, fields: &[(u8, u8, u8)]) -> &mut Self {
        self.body.extend([0x40 | local, 0, u8::from(big)]);
        self.body.extend(if big { global.to_be_bytes() } else { global.to_le_bytes() });
        self.body.push(fields.len() as u8);
        self.body.extend(fields.iter().flat_map(|&(n, s, b)| [n, s, b]));
        self
    }

    /// A data message under `head`: each field `set` gives, the rest invalid.
    pub fn data(&mut self, head: u8, fields: &[(u8, u8, u8)], big: bool, set: &[(u8, i64)]) -> &mut Self {
        self.body.push(head);
        for &(number, size, base) in fields {
            let v = set.iter().find(|(n, _)| *n == number).map_or(invalid(base), |(_, v)| *v) as u64;
            let le = v.to_le_bytes();
            let bytes = &le[..usize::from(size)];
            if big {
                self.body.extend(bytes.iter().rev());
            } else {
                self.body.extend(bytes);
            }
        }
        self
    }

    pub fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.body.extend(bytes);
        self
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut file = vec![14, 0x10, 0x5c, 0x08];
        file.extend((self.body.len() as u32).to_le_bytes());
        file.extend(b".FIT\0\0");
        file.extend(&self.body);
        file.extend([0, 0]);
        file
    }
}

/// An hour's ride at 1 Hz as VANA writes it: power 200 to 259 W each minute,
/// heart rate climbing a beat a minute from 120, a loop of GPS unless `indoor`.
pub fn vana_ride(indoor: bool, with_power: bool) -> Vec<u8> {
    let mut fit = Fit::default();
    fit.define(3, 20, false, RECORD).define(5, 18, false, SESSION);
    for i in 0..3600i64 {
        let angle = i as f64 / 3600.0 * std::f64::consts::TAU;
        let mut set = vec![(253, i64::from(START) + i), (3, 120 + i / 60), (5, i * 830), (2, ((100.0 + i as f64 / 100.0 + 500.0) * 5.0) as i64)];
        if with_power {
            set.push((7, 200 + i % 60));
        }
        if !indoor {
            set.push((0, semicircles(52.52 + 0.05 * angle.sin())));
            set.push((1, semicircles(13.40 + 0.08 * angle.cos())));
        }
        fit.data(3, RECORD, false, &set);
    }
    let mut session = vec![(253, i64::from(START) + 3600), (2, i64::from(START)), (8, 3_600_000), (9, 2_988_000), (16, 150), (22, 412)];
    if with_power {
        session.extend([(20, 229), (34, 240)]);
    }
    fit.data(5, SESSION, false, &session);
    fit.bytes()
}

#[test]
fn a_vana_ride_reads_back_as_power_and_heart_rate_downsampled() {
    let activity = decode(&vana_ride(false, true)).unwrap();
    assert_eq!(activity.records.len(), 3600);
    assert_eq!(activity.records[0].ts, Some(START));
    assert_eq!(activity.records[0].power, Some(200));
    assert_eq!(activity.records[0].heart, Some(120));
    assert!((activity.records[0].altitude_m.unwrap() - 100.0).abs() < 0.3);
    let session = activity.session.unwrap();
    assert_eq!((session.avg_power, session.normalized_power, session.avg_heart, session.ascent_m), (Some(229), Some(240), Some(150), Some(412)));
    let ride = Ride::of(&activity);
    assert_eq!(ride.power.len(), BUCKETS);
    assert_eq!(ride.heart.len(), BUCKETS);
    // 30 s a bucket: the first holds 200 to 229 W, and its first minute's heart rate.
    assert_eq!(ride.power[0], Some(214.5));
    assert_eq!(ride.heart[0], Some(120.0));
    assert_eq!(ride.heart[BUCKETS - 1], Some(179.0));
    let track = ride.track("f12-17", 60);
    assert!(track.found && track.power && track.heart && track.route);
    assert_eq!(track.id, "f12-17");
    assert_eq!(track.title, "Tue 24 Nov, 07:12");
    assert_eq!(track.date, "Tue 24 Nov 2026");
    assert_eq!(track.moving, "1:00:00");
    assert_eq!(track.subtitle, "1:00:00 · 29.9 km · 412 m climb");
    assert_eq!((track.average_power.as_str(), track.normalized_power.as_str(), track.average_heart.as_str()), ("229 W", "240 W", "150 bpm"));
    assert!(track.power_line.starts_with("M0 ") && track.power_line.matches(" L").count() == BUCKETS - 1, "one line of 120 points");
    assert!(track.power_area.starts_with("M0 100") && track.power_area.ends_with(" L1000 100 Z"));
    assert_eq!(track.power_max, format!("{:.0} W", 244.5));
    assert_eq!(track.heart_max, "179 bpm");
    assert!((0.0..100.0).contains(&track.power_average_y));
}

#[test]
fn a_ride_without_gps_has_no_route() {
    let ride = Ride::of(&decode(&vana_ride(true, true)).unwrap());
    assert!(ride.route.is_empty());
    let track = ride.track("i0-16", 0);
    assert!(track.power && track.heart && !track.route);
    assert_eq!((track.route_line.as_str(), track.route_box.as_str()), ("", ""));
}

#[test]
fn a_ride_without_power_has_no_power_series() {
    let ride = Ride::of(&decode(&vana_ride(false, false)).unwrap());
    assert!(ride.power.is_empty());
    assert_eq!(ride.heart.len(), BUCKETS);
    let track = ride.track("f1-2", 0);
    assert!(!track.power && track.heart);
    assert_eq!((track.power_line.as_str(), track.power_area.as_str(), track.power_max.as_str()), ("", "", ""));
    assert_eq!((track.average_power.as_str(), track.normalized_power.as_str()), ("—", "—"));
}

/// A ride along the edges of a box `dlat` by `dlon` degrees at `lat`, in `n` samples.
fn boxed(lat: f64, dlat: f64, dlon: f64, n: i64) -> Vec<u8> {
    let mut fit = Fit::default();
    fit.define(0, 20, false, RECORD);
    for i in 0..n {
        let t = i as f64 / (n - 1) as f64;
        let (y, x) = if t < 0.5 { (t * 2.0 * dlat, 0.0) } else { (dlat, (t - 0.5) * 2.0 * dlon) };
        fit.data(0, RECORD, false, &[(253, i64::from(START) + i), (0, semicircles(lat + y)), (1, semicircles(10.0 + x))]);
    }
    fit.bytes()
}

#[test]
fn the_route_keeps_its_aspect_ratio_in_a_1000_box() {
    // At 60° a degree of longitude is half one of latitude: square.
    let square = Ride::of(&decode(&boxed(60.0, 0.01, 0.02, 5000)).unwrap());
    assert!((square.route_size.0 - 1000.0).abs() < 2.0 && (square.route_size.1 - 1000.0).abs() < 2.0, "{:?}", square.route_size);
    assert!(square.route.len() <= ROUTE_POINTS);
    // At the equator the same box is twice as wide as tall.
    let wide = Ride::of(&decode(&boxed(0.0, 0.01, 0.02, 400)).unwrap());
    assert!((wide.route_size.0 - 1000.0).abs() < 1.0 && (wide.route_size.1 - 500.0).abs() < 1.0, "{:?}", wide.route_size);
    assert!(wide.route.iter().all(|&(x, y)| (0.0..=1000.5).contains(&x) && (0.0..=500.5).contains(&y)));
    // North is up: it starts at the bottom left and ends at the top right.
    assert_eq!(wide.route.first().map(|p| (p.0.round(), p.1.round())), Some((0.0, 500.0)));
    assert_eq!(wide.route.last().map(|p| (p.0.round(), p.1.round())), Some((1000.0, 0.0)));
    let track = wide.track("f1-2", 0);
    assert_eq!(track.route_box, "-40 -40 1080 580");
    assert_eq!((track.start_x, track.start_y, track.end_x, track.end_y), (0.0, 500.0, 1000.0, 0.0));
    assert!(track.route_line.starts_with("M0 500 L"));
}

#[test]
fn a_malformed_file_is_an_error_not_a_panic() {
    assert!(decode(&[]).is_err());
    assert!(decode(b"not a fit file at all").is_err());
    let mut undefined = Fit::default();
    undefined.raw(&[0x02, 1, 2, 3]);
    assert_eq!(decode(&undefined.bytes()), Err("the ride's file uses message 2 before defining it".into()));
    // Every cut of a real file, and every byte flipped in its first records, reads or fails without a panic.
    let ride = vana_ride(false, true);
    for len in (0..600).chain([ride.len() / 2, ride.len() - 3]) {
        let _ = decode(&ride[..len]);
    }
    for at in 0..400 {
        let mut bent = ride.clone();
        bent[at] ^= 0xa5;
        let _ = decode(&bent);
    }
    let cut = decode(&ride[..ride.len() / 2]).unwrap();
    assert!(!cut.records.is_empty() && cut.records.len() < 3600 && cut.session.is_none(), "a cut file reads up to the cut");
    let _ = Ride::of(&cut).track("x", 0);
}

#[test]
fn big_endian_fields_compressed_timestamps_and_developer_fields_read() {
    let mut fit = Fit::default();
    fit.define(1, 20, true, &[(253, 4, 0x86), (7, 2, 0x84), (3, 1, 0x02)]);
    fit.data(1, &[(253, 4, 0x86), (7, 2, 0x84), (3, 1, 0x02)], true, &[(253, i64::from(START)), (7, 300), (3, 140)]);
    // A definition with one developer field of 3 bytes after the fields.
    fit.raw(&[0x60 | 2, 0, 0, 20, 0, 1, 7, 2, 0x84, 1, 0, 3, 0]);
    fit.raw(&[2, 0x2c, 0x01, 9, 9, 9]);
    // Compressed headers for local 1 need its definition without the timestamp.
    fit.define(1, 20, false, &[(7, 2, 0x84)]);
    let offset = (START + 3) & 0x1f;
    fit.raw(&[0x80 | (1 << 5) | offset as u8, 0x90, 0x01]);
    let wrapped = (START + 30) & 0x1f;
    fit.raw(&[0x80 | (1 << 5) | wrapped as u8, 0x91, 0x01]);
    let records = decode(&fit.bytes()).unwrap().records;
    let got: Vec<(Option<u32>, Option<u16>, Option<u8>)> = records.iter().map(|r: &Record| (r.ts, r.power, r.heart)).collect();
    assert_eq!(got, [(Some(START), Some(300), Some(140)), (None, Some(300), None), (Some(START + 3), Some(400), None), (Some(START + 30), Some(401), None),]);
}

#[test]
fn a_file_without_a_session_works_its_numbers_out_from_the_records() {
    let mut fit = Fit::default();
    fit.define(3, 20, false, RECORD);
    for i in 0..600i64 {
        let climb = if i < 300 { i as f64 / 10.0 } else { 30.0 - (i - 300) as f64 / 10.0 };
        fit.data(
            3,
            RECORD,
            false,
            &[(253, i64::from(START) + i), (7, if i < 300 { 100 } else { 300 }), (3, 130), (5, i * 1000), (78, ((climb + 500.0) * 5.0) as i64)],
        );
    }
    let ride = Ride::of(&decode(&fit.bytes()).unwrap());
    assert_eq!(ride.moving_s, Some(599));
    assert_eq!(ride.avg_power, Some(200.0));
    assert_eq!(ride.avg_heart, Some(130.0));
    assert_eq!(ride.distance_m, Some(5990.0));
    assert!((ride.ascent_m.unwrap() - 29.9).abs() < 0.5, "{:?}", ride.ascent_m);
    // Five minutes at 100 W and five at 300 W: NP above the 200 W average.
    let np = ride.normalized_power.unwrap();
    assert!(np > 230.0 && np < 260.0, "{np}");
}

