use super::*;
use crate::ride::course::gpx::Gpx;
use crate::ride::geo::Frame;
use std::vec::Vec;

fn frame() -> Frame {
    Frame::at((0, 0))
}

/// A point `east` and `north` metres from 0, 0.
fn point((east, north): (f32, f32)) -> Point {
    let (lat, lon) = frame().locate((east, north));
    Point::new(lat, lon).unwrap()
}

/// A segment through `legs`, in metres, a point every 10 m, rising by
/// `grade` (a fraction) along it.
fn segment(id: u64, legs: &[(f32, f32)], grade: f32) -> (Summary, Vec<Placed>) {
    let mut path: Vec<Placed> = Vec::new();
    let mut push = |at: (f32, f32)| {
        let along = path
            .last()
            .map_or(0.0, |p: &Placed| p.along + distance(p.at(), at));
        path.push(Placed {
            east: at.0,
            north: at.1,
            along,
            ele_dm: (along * grade * 10.0) as i32 + 5_000,
        });
    };
    push(legs[0]);
    for pair in legs.windows(2) {
        let steps = (distance(pair[0], pair[1]) / 10.0).ceil() as usize;
        for k in 1..=steps {
            let t = k as f32 / steps as f32;
            push((
                pair[0].0 + t * (pair[1].0 - pair[0].0),
                pair[0].1 + t * (pair[1].1 - pair[0].1),
            ));
        }
    }
    let toward = path.iter().find(|p| p.along >= 20.0).unwrap();
    let mut summary = Summary {
        id,
        distance_m: path.last().unwrap().along as u32,
        pr_ms: NO_PR,
        crc: 0,
        start: point(legs[0]),
        end: point(*legs.last().unwrap()),
        bearing: crate::ride::geo::bearing(legs[0], toward.at()),
        ..Summary::BLANK
    };
    summary.set_name(b"test");
    (summary, path)
}

/// Fixes a second apart at `speed` m/s along `legs`, from `t0` ms.
fn fixes(legs: &[(f32, f32)], speed: f32, t0: u64) -> Vec<Fix> {
    let mut out = Vec::new();
    let mut t = t0;
    let mut carry = 0.0;
    for pair in legs.windows(2) {
        let length = distance(pair[0], pair[1]);
        let heading = crate::ride::geo::bearing(pair[0], pair[1]);
        let mut at = carry;
        while at < length {
            let f = at / length;
            out.push(Fix {
                at: (
                    pair[0].0 + f * (pair[1].0 - pair[0].0),
                    pair[0].1 + f * (pair[1].1 - pair[0].1),
                ),
                heading: Some(heading),
                moving: true,
                taken_ms: t,
            });
            t += 1_000;
            at += speed;
        }
        carry = at - length;
    }
    out
}

struct Ride {
    engine: Engine,
    segments: Vec<Summary>,
    paths: Vec<Vec<Placed>>,
    events: Vec<(u64, Event)>,
}

impl Ride {
    fn new(segments: Vec<(Summary, Vec<Placed>)>) -> Self {
        let (segments, paths) = segments.into_iter().unzip();
        Self {
            engine: Engine::new(),
            segments,
            paths,
            events: Vec::new(),
        }
    }

    fn path(&self) -> &[Placed] {
        match self.engine.state() {
            State::Active(a) => &self.paths[usize::from(a.segment)],
            State::Armed(o) => &self.paths[usize::from(o.segment)],
            _ => &[],
        }
    }

    fn take(&mut self, fix: Fix) -> Option<Event> {
        let path = self.path().to_vec();
        let tally = Tally {
            distance_mm: fix.taken_ms,
            ..Tally::default()
        };
        let event = self
            .engine
            .observe(fix, &self.segments, &frame(), &path, tally);
        if let Some(event) = event {
            self.events.push((fix.taken_ms, event));
        }
        event
    }

    fn ride(&mut self, fixes: &[Fix]) {
        for &fix in fixes {
            self.take(fix);
        }
    }

    /// Ride until `event`, or panic: the fix's time.
    fn until(&mut self, fixes: &[Fix], event: Event) -> u64 {
        for &fix in fixes {
            if self.take(fix) == Some(event) {
                return fix.taken_ms;
            }
        }
        panic!("no {event:?}: {:?}, {:?}", self.events, self.engine.state());
    }

    fn accept(&mut self) -> bool {
        let Some(k) = self.engine.offered() else {
            return false;
        };
        let k = usize::from(k);
        self.engine.accept(&self.segments[k], &self.paths[k])
    }

    fn offered(&self) -> Option<u64> {
        match self.engine.state() {
            State::Offered(o) => Some(o.id),
            _ => None,
        }
    }
}

const NORTH_KM: [(f32, f32); 2] = [(0.0, 0.0), (0.0, 1_000.0)];

#[test]
fn a_segment_is_offered_within_150_m_of_its_start_heading_its_way() {
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    let approach = fixes(&[(0.0, -400.0), (0.0, -10.0)], 8.0, 0);
    let at = ride.until(&approach, Event::Offered);
    let fix = approach.iter().find(|f| f.taken_ms == at).unwrap();
    assert!((-OFFER_M..-OFFER_M + 9.0).contains(&fix.at.1), "{fix:?}");
    assert_eq!(ride.offered(), Some(7));

    // Across it, heading east: not its way.
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    ride.ride(&fixes(&[(-140.0, -20.0), (-5.0, -20.0)], 8.0, 0));
    assert_eq!(ride.events, []);
    // Its way but away from its start, and standing still near it.
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    ride.ride(&fixes(&[(0.0, 30.0), (0.0, 140.0)], 8.0, 0));
    let mut still = fixes(&[(0.0, -100.0), (0.0, -20.0)], 8.0, 100_000);
    still.iter_mut().for_each(|f| f.moving = false);
    ride.ride(&still);
    assert_eq!(ride.events, []);
    // 40 degrees off its bearing is near enough.
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    let off = 40f32.to_radians();
    ride.until(
        &fixes(
            &[(-140.0 * off.sin(), -140.0 * off.cos()), (0.0, 0.0)],
            8.0,
            0,
        ),
        Event::Offered,
    );
}

#[test]
fn of_several_the_longest_is_offered_and_one_at_a_time() {
    let short = segment(1, &[(0.0, 0.0), (0.0, 500.0)], 0.0);
    let long = segment(2, &[(5.0, 0.0), (5.0, 2_000.0)], 0.0);
    let middle = segment(3, &[(-5.0, 0.0), (-5.0, 1_000.0)], 0.0);
    let mut ride = Ride::new(std::vec![short, long, middle]);
    ride.until(&fixes(&[(0.0, -300.0), (0.0, 0.0)], 8.0, 0), Event::Offered);
    assert_eq!(ride.offered(), Some(2));
    assert_eq!(ride.events.len(), 1);
}

#[test]
fn an_ignored_offer_is_discarded_50_m_past_the_start_for_the_ride() {
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    let through = fixes(&[(0.0, -200.0), (0.0, 200.0)], 8.0, 0);
    let offered = ride.until(&through, Event::Offered);
    let at = ride.until(&through[offered as usize / 1000 + 1..], Event::Ignored);
    let fix = through.iter().find(|f| f.taken_ms == at).unwrap();
    assert!(
        (IGNORED_PAST_M..IGNORED_PAST_M + 9.0).contains(&fix.at.1),
        "{fix:?}"
    );
    assert_eq!(*ride.engine.state(), State::Idle);
    // Round again: not offered again this ride.
    ride.ride(&fixes(
        &[
            (0.0, 200.0),
            (300.0, 200.0),
            (300.0, -200.0),
            (0.0, -200.0),
            (0.0, 100.0),
        ],
        8.0,
        200_000,
    ));
    assert_eq!(ride.events.len(), 2, "{:?}", ride.events);
    // A new ride offers it again.
    ride.engine.reset();
    ride.until(
        &fixes(&[(0.0, -200.0), (0.0, 0.0)], 8.0, 500_000),
        Event::Offered,
    );
}

#[test]
fn an_offer_left_before_its_start_is_discarded() {
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    ride.until(
        &fixes(&[(0.0, -200.0), (0.0, -100.0)], 8.0, 0),
        Event::Offered,
    );
    let at = ride.until(
        &fixes(&[(0.0, -100.0), (0.0, -300.0)], 8.0, 20_000),
        Event::Ignored,
    );
    assert!(at <= 20_000 + 5_000, "{at}");
    assert!(ride.engine.hides(0));
}

#[test]
fn a_discard_hides_the_segment_for_the_ride() {
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    let through = fixes(&[(0.0, -200.0), (0.0, 1_100.0)], 8.0, 0);
    ride.until(&through, Event::Offered);
    assert!(ride.engine.discard());
    assert!(!ride.engine.discard(), "nothing left to discard");
    ride.ride(&through);
    assert_eq!(ride.events.len(), 1, "{:?}", ride.events);
    assert_eq!(*ride.engine.state(), State::Idle);
}

#[test]
fn an_accept_after_the_line_is_backdated_to_the_crossing() {
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    // Fixes 8 m apart from 196 m south: one 4 m before the line at
    // 24 s, the next 4 m past it at 25 s.
    let through = fixes(&[(0.0, -196.0), (0.0, 1_100.0)], 8.0, 0);
    ride.until(&through, Event::Offered);
    let late: Vec<Fix> = through.iter().copied().filter(|f| f.at.1 <= 36.0).collect();
    ride.ride(&late[ride.events[0].0 as usize / 1000 + 1..]);
    assert!(ride.accept());
    let State::Active(attempt) = *ride.engine.state() else {
        panic!("{:?}", ride.engine.state());
    };
    assert_eq!(attempt.started_ms, 24_500, "interpolated between the fixes");
    assert_eq!(
        attempt.start.distance_mm, 25_000,
        "the tally at the crossing"
    );
    assert!((35.0..37.0).contains(&attempt.along_m), "{attempt:?}");
    assert!(attempt.covered_m > 30.0, "{attempt:?}");
    let rest: Vec<Fix> = through.iter().copied().filter(|f| f.at.1 > 36.0).collect();
    ride.until(&rest, Event::Finished);
    let State::Finished(finish) = *ride.engine.state() else {
        panic!();
    };
    // 1000 m at 8 m/s from the crossing at 24.5 s.
    assert_eq!(finish.elapsed_ms, 125_000);
    assert_eq!(finish.pr_delta_ms, None);
    assert_eq!(finish.start.distance_mm, 25_000);
}

#[test]
fn an_accept_before_the_line_arms_the_attempt_until_it() {
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    let through = fixes(&[(0.0, -196.0), (0.0, 1_100.0)], 8.0, 0);
    ride.until(&through, Event::Offered);
    assert!(ride.accept());
    assert!(matches!(ride.engine.state(), State::Armed(_)));
    let at = ride.until(
        &through[ride.events[0].0 as usize / 1000 + 1..],
        Event::Started,
    );
    assert_eq!(at, 25_000);
    let State::Active(attempt) = *ride.engine.state() else {
        panic!();
    };
    assert_eq!(attempt.started_ms, 24_500);
    assert_eq!(
        ride.engine.live(34_500, &ride.paths[0]).unwrap().elapsed_ms,
        10_000
    );
}

#[test]
fn the_far_leg_of_an_out_and_back_never_stands_in_for_the_near_one() {
    // North 500 m, round, and back 10 m east of the way out.
    let legs = [(0.0, 0.0), (0.0, 500.0), (10.0, 500.0), (10.0, 0.0)];
    let mut ride = Ride::new(std::vec![segment(7, &legs, 0.0)]);
    let approach = fixes(&[(0.0, -100.0), (0.0, 0.0)], 8.0, 0);
    ride.until(&approach, Event::Offered);
    assert!(ride.accept());
    let out = fixes(
        &[(0.0, 0.0), (0.0, 500.0), (10.0, 500.0), (10.0, -40.0)],
        8.0,
        20_000,
    );
    let mut alongs = Vec::new();
    for &fix in &out {
        ride.take(fix);
        if let State::Active(a) = ride.engine.state() {
            alongs.push((fix.at, a.along_m));
        }
    }
    for &((east, north), along) in &alongs {
        let truth = if east < 5.0 {
            north
        } else {
            510.0 + (500.0 - north)
        };
        assert!(
            (along - truth).abs() < 12.0,
            "at {east},{north}: {along} for {truth}"
        );
    }
    assert!(
        matches!(ride.engine.state(), State::Finished(_)),
        "{:?}",
        ride.engine.state()
    );
}

#[test]
fn a_hairpin_keeps_the_match_on_the_leg_ridden() {
    // Up a switchback: legs 20 m apart.
    let legs = [
        (0.0, 0.0),
        (0.0, 300.0),
        (20.0, 300.0),
        (20.0, 0.0),
        (40.0, 0.0),
        (40.0, 300.0),
    ];
    let mut ride = Ride::new(std::vec![segment(7, &legs, 0.08)]);
    ride.until(&fixes(&[(0.0, -100.0), (0.0, 0.0)], 6.0, 0), Event::Offered);
    assert!(ride.accept());
    let up = fixes(&legs, 6.0, 20_000);
    for &fix in &up {
        ride.take(fix);
        if let State::Active(a) = ride.engine.state() {
            let leg = (fix.at.0 / 20.0).round() as usize;
            let truth = match leg {
                0 => fix.at.1,
                1 => 320.0 + (300.0 - fix.at.1),
                _ => 640.0 + fix.at.1,
            };
            assert!(
                (a.along_m - truth).abs() < 25.0,
                "{fix:?}: {} for {truth}",
                a.along_m
            );
        }
    }
    let grade = ride.engine.live(0, &ride.paths[0]).map(|l| l.grade_tenths);
    assert!(grade.is_none() || matches!(ride.engine.state(), State::Finished(_)));
}

#[test]
fn off_the_path_for_10_s_abandons_the_attempt() {
    let mut ride = Ride::new(std::vec![segment(7, &NORTH_KM, 0.0)]);
    ride.until(&fixes(&[(0.0, -100.0), (0.0, 0.0)], 8.0, 0), Event::Offered);
    assert!(ride.accept());
    ride.ride(&fixes(&[(0.0, 0.0), (0.0, 300.0)], 8.0, 20_000));
    // 60 m off for 9 s, back on, then off again for 10 s.
    let t = 60_000;
    let off = |k: u64, east: f32| Fix {
        at: (east, 300.0 + k as f32 * 8.0),
        heading: Some(0),
        moving: true,
        taken_ms: t + k * 1_000,
    };
    for k in 0..10 {
        ride.take(off(k, 60.0));
    }
    ride.take(off(10, 5.0));
    assert!(
        matches!(ride.engine.state(), State::Active(_)),
        "{:?}",
        ride.engine.state()
    );
    for k in 11..21 {
        assert_eq!(ride.take(off(k, 60.0)), None, "{k}");
    }
    assert_eq!(ride.take(off(21, 60.0)), Some(Event::Abandoned));
    assert!(matches!(
        ride.engine.state(),
        State::Abandoned { at_ms: 81_000, .. }
    ));
}

#[test]
fn the_end_finishes_only_with_90_percent_covered() {
    // Out and back, ending 10 m from its start.
    let legs = [(0.0, 0.0), (0.0, 500.0), (10.0, 500.0), (10.0, 0.0)];
    let mut ride = Ride::new(std::vec![segment(7, &legs, 0.0)]);
    ride.until(&fixes(&[(0.0, -100.0), (0.0, 0.0)], 8.0, 0), Event::Offered);
    assert!(ride.accept());
    // 40 m up and straight back past the end: too little covered.
    ride.ride(&fixes(
        &[(0.0, 0.0), (0.0, 40.0), (10.0, 40.0), (10.0, -30.0)],
        8.0,
        20_000,
    ));
    assert!(
        !ride.events.iter().any(|(_, e)| *e == Event::Finished),
        "{:?}",
        ride.events
    );
}

#[test]
fn the_delta_to_the_pr_is_elapsed_minus_the_pr_for_the_fraction_done() {
    let (mut summary, path) = segment(7, &NORTH_KM, 0.05);
    summary.pr_ms = 100_000;
    let mut ride = Ride::new(std::vec![(summary, path)]);
    ride.until(&fixes(&[(0.0, -100.0), (0.0, 0.0)], 5.0, 0), Event::Offered);
    assert!(ride.accept());
    // 5 m/s from the line at 20 s: half way at 120 s, 100 s for half the
    // PR's 50 s.
    let through = fixes(&[(0.0, 0.0), (0.0, 1_100.0)], 5.0, 20_000);
    ride.ride(&through[..=100]);
    let live = ride.engine.live(120_000, &ride.paths[0]).unwrap();
    assert!((495..=505).contains(&live.along_m), "{live:?}");
    assert!(
        (49_000..=51_000).contains(&live.delta_ms.unwrap()),
        "{live:?}"
    );
    assert!((498..=502).contains(&live.done_permille), "{live:?}");
    assert_eq!(live.to_go_m + live.along_m, 1_000);
    assert!((48..=52).contains(&live.grade_tenths.unwrap()), "{live:?}");
    ride.until(&through[101..], Event::Finished);
    let State::Finished(finish) = *ride.engine.state() else {
        panic!();
    };
    assert_eq!(finish.elapsed_ms, 200_000);
    assert_eq!(finish.pr_delta_ms, Some(100_000));
    assert_eq!(finish.distance_m, 1_000);
}

#[test]
fn an_upload_keeps_elevations_beside_its_thinned_path() {
    let mut upload = std::boxed::Box::new(Upload::new());
    let mut gpx = Gpx::new();
    let mut xml = std::string::String::from("<gpx><trk><trkseg>");
    // 5 km of a winding climb, a point every 2 m, every third without ele.
    for k in 0..2_500 {
        let north = k as f32 * 2.0;
        let east = 40.0 * (north / 60.0).sin();
        let p = point((east, north));
        let ele = match k % 3 {
            2 => std::string::String::new(),
            _ => std::format!("<ele>{:.1}</ele>", 100.0 + north * 0.06),
        };
        xml.push_str(&std::format!(
            r#"<trkpt lat="{}" lon="{}">{ele}</trkpt>"#,
            p.lat_e7 as f64 / 1e7,
            p.lon_e7 as f64 / 1e7
        ));
    }
    xml.push_str("</trkseg></trk></gpx>");
    let (course, mut profile) = upload.parts();
    gpx.start(course, &mut profile);
    for piece in xml.as_bytes().chunks(97) {
        let (course, mut profile) = upload.parts();
        gpx.feed(piece, course, &mut profile);
    }
    let (course, mut profile) = upload.parts();
    gpx.finish(course, &mut profile).unwrap();
    let built = upload.build().unwrap();
    assert!(built.len <= PATH && built.len > 50, "{built:?}");
    assert!((5_200..5_800).contains(&built.distance_m), "{built:?}");
    let points = upload.points(&built);
    assert!(points.windows(2).all(|p| p[0].along_dm < p[1].along_dm));
    for p in points {
        let (_, north) = frame().place(p.at.lat_e7, p.at.lon_e7);
        let want = (1_000.0 + north * 0.6) as i32;
        assert!((p.ele_dm - want).abs() <= 3, "{p:?} for {want}");
    }
    assert!(angle_off(built.bearing, 0) < TURN / 8, "{built:?}");
    // A record of it decodes as it was.
    let mut bytes = Vec::new();
    path::encode(9, points, |b| bytes.extend_from_slice(b));
    assert_eq!(bytes.len(), path::record_len(points.len()));
    let head = path::Head::decode(bytes[..16].try_into().unwrap()).unwrap();
    assert_eq!(
        (head.id, head.points, head.key),
        (9, points.len(), path::key(9, points))
    );
}

#[test]
fn a_path_without_elevations_keeps_none_and_shows_no_grade() {
    let mut upload = std::boxed::Box::new(Upload::new());
    let (course, mut profile) = upload.parts();
    let mut builder = crate::ride::course::Builder::new();
    builder.start(course, &mut profile);
    for k in 0..100 {
        builder.push(course, point((0.0, k as f32 * 10.0)), &mut profile);
    }
    builder.finish(course, &mut profile);
    let built = upload.build().unwrap();
    assert!(
        upload
            .points(&built)
            .iter()
            .all(|p| p.ele_dm == NO_ELEVATION)
    );
    let placed: Vec<Placed> = upload
        .points(&built)
        .iter()
        .map(|p| Placed::of(&frame(), p))
        .collect();
    assert_eq!(grade(&placed, 300.0), None);
}
