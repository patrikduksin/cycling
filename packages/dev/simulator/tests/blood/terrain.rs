use crate::blood_sim;
use firmware_services::positioning::Acquisition;
use serde_json::{Value, json};
use shell_simulator::route::{Nmea, Point};
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use terrain::{Fix, Lookahead, Status};
use vana_domain::ride::climb_ahead::{ClimbAhead, Forecast};

const DATA: &str = "../../firmware/terrain/tests/data";

fn climb(predicted: Option<ClimbAhead>) -> Value {
    let Some(c) = predicted else {
        return Value::Null;
    };
    json!({ "summary": super::climb::summary(Some(c.summary)), "open": c.open })
}

fn terrain_report(engine: &mut Lookahead<'_>, forecast: &mut Forecast, mut pack: &[u8]) -> Value {
    for _ in 0..90 {
        let status = engine.step(&mut pack);
        if status == Status::Working {
            continue;
        }
        assert_eq!(status, Status::Idle);
        let a = engine.ahead();
        forecast.update(a);
        return json!({
            "status": "Idle", "issue": null, "loads": engine.loads(), "generation": a.generation,
            "samples": a.len, "confidence": a.confidence,
            "end": a.matched.map(|_| format!("{:?}", a.end)),
            "altitude_dm": a.matched.map(|m| m.z_dm),
            "current": climb(forecast.current()), "upcoming": climb(forecast.upcoming()),
            "pinned": null, "progress": null,
        });
    }
    panic!("terrain did not settle in 900 ms");
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn g21_and_lost_fix_through_the_mounted_pack() {
    let path = format!("{DATA}/farellones.terrain");
    let pack = std::fs::read(&path).unwrap();
    let track = std::fs::read_to_string(format!("{DATA}/farellones-g21.csv")).unwrap();
    let mut arena = vec![0; 64 * terrain::PAGE_BYTES];
    let mut engine = Lookahead::new(&mut arena, 10_000.);
    let mut forecast = Forecast::default();
    let receiver = Nmea::new(12 * 3600, (1, 1, 27));
    let mut gps = Acquisition::default();
    let mut trace = String::new();
    let mut expected = Vec::new();
    let mut at = 0;
    for line in track.lines().filter(|s| !s.starts_with('#')) {
        let mut xyz = line.split(',').map(|s| s.parse::<f64>().unwrap());
        let p = Point::new(xyz.next().unwrap(), xyz.next().unwrap());
        at += 1000;
        let bytes = receiver.fix(at, p, 6., 84., 10);
        gps.ingest(at, &bytes, 0, 0);
        for sentence in std::str::from_utf8(&bytes).unwrap().lines() {
            writeln!(&mut trace, "{at} NMEA {sentence}").unwrap();
        }
        writeln!(&mut trace, "{} SHOW", at + 900).unwrap();
        let fix = gps.snapshot(at).gps;
        engine.fix(Fix::from_e7(
            fix.latitude_e7.unwrap(),
            fix.longitude_e7.unwrap(),
            at,
        ));
        expected.push(terrain_report(&mut engine, &mut forecast, &pack));
    }
    assert!(expected.iter().any(|r| r["current"].is_object()));
    assert!(expected.iter().any(|r| r["upcoming"].is_object()));
    engine.lost();
    expected.push(terrain_report(&mut engine, &mut forecast, &pack));
    writeln!(&mut trace, "{} SHOW", at + 8000).unwrap();

    let mut child = Command::new(blood_sim())
        .args(["-", "--ride", "--terrain", &path])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(trace.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(text.lines().count(), expected.len());
    for (line, reference) in text.lines().zip(expected) {
        let row: Value = serde_json::from_str(line).unwrap();
        assert_eq!(row["terrain"], reference, "at {} ms", row["at_ms"]);
    }
}
