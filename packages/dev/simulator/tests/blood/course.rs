use super::super::blood_sim;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::{env, fs, process::Command};
use vana_domain::ride::breadcrumb::{Breadcrumb, Crumb, Reported};
use vana_domain::ride::course::{
    self, Builder, Course, Point,
    follow::{Follower, Input},
    nav::Sign,
    turns::Turn,
};

fn navigation(follower: &Follower, now: u64) -> Value {
    let (sign, glyph, distance) = match follower.shown(now).sign {
        Sign::None => ("None", None, None),
        Sign::Chip { glyph, distance } => ("Chip", Some(glyph), Some(distance)),
        Sign::Turn { glyph, distance } => ("Turn", Some(glyph), Some(distance)),
        Sign::OffCourse { back } => ("OffCourse", None, Some(back)),
        Sign::Arrived => ("Arrived", None, None),
        Sign::TurnAround => ("TurnAround", None, None),
    };
    json!({
        "following": follower.following(),
        "sign": sign,
        "glyph": glyph.map(|g| format!("{g:?}")),
        "distance": distance.map(|d| d.to_string()),
        "unit": distance.map(|d| format!("{:?}", d.unit())),
    })
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn course_signs_match_rust() {
    let mut course = Course::empty();
    let mut builder = Builder::new();
    builder.start(&mut course, &mut ());
    for (lat, lon) in [(0, 0), (40_000, 0), (40_000, 20_000), (60_000, 20_000)] {
        builder.push(&mut course, Point::new(lat, lon).unwrap(), &mut ());
    }
    builder.finish(&mut course, &mut ());

    // One step is about 11 m at the equator. Lose GPS, then ride west
    // off the approach and return before the two turns.
    let fixes = (0..=10)
        .map(|n| Some((n, 0)))
        .chain([None; 6])
        .chain((11..=20).map(|n| Some((n, 0))))
        .chain((-7..0).rev().map(|e| Some((20, e))))
        .chain((-6..=0).map(|e| Some((20, e))))
        .chain((21..=40).map(|n| Some((n, 0))))
        .chain((1..=20).map(|e| Some((40, e))))
        .chain((41..=60).map(|n| Some((n, 20))));
    let mut crumbs = [Crumb::default(); 128];
    let mut breadcrumb = Breadcrumb::new(&mut crumbs);
    let mut line = [Crumb::default(); 4];
    let mut turns = [Turn::default(); 4];
    let mut follower = Follower::new(&mut line, &mut turns);
    let mut trace = String::from("0 ACT\n");
    let mut expected = Vec::new();
    for (now, point) in (1_u64..).map(|s| s * 1000).zip(fixes) {
        let location = point.map(|(n, e)| (n * 1000, e * 1000));
        if let Some((lat, lon)) = location {
            writeln!(trace, "{now} GPS_FIX {lat} {lon} {now} 1 11120").unwrap();
        } else {
            writeln!(trace, "{now} GPS_LOST").unwrap();
        }
        writeln!(trace, "{now} SHOW").unwrap();
        let reported = location.map(|location_e7| Reported {
            location_e7,
            taken_loop_ms: now,
        });
        follower.handle(Input::Observe {
            now,
            fix: breadcrumb.observe(reported, now),
            speed_mm_s: reported.map(|_| 11_120),
            paused: false,
        });
        if now == 1000 {
            follower.handle(Input::Course {
                points: course.points(),
                frame: breadcrumb.frame(),
                read: &mut |_| None,
            });
        }
        expected.push(navigation(&follower, now));
    }

    let dir = env::temp_dir().join(format!("blood-course-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut bytes = Vec::new();
    course::encode(&course, |chunk| bytes.extend_from_slice(chunk));
    fs::write(dir.join("course.dat"), bytes).unwrap();
    fs::write(dir.join("ride.trace"), trace).unwrap();
    let output = Command::new(blood_sim())
        .arg(dir.join("ride.trace"))
        .args(["--ride", "--course"])
        .arg(dir.join("course.dat"))
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(text.lines().count(), expected.len());
    for (line, want) in text.lines().zip(expected) {
        let row: Value = serde_json::from_str(line).unwrap();
        let actual = row["navigation"]
            .as_object()
            .expect("SHOW missing navigation object");
        for (field, value) in want.as_object().unwrap() {
            assert_eq!(actual.get(field), Some(value), "{} {field}", row["at_ms"]);
        }
    }
}
