use crate::blood_sim;
use firmware_services::positioning::Acquisition;
use serde_json::{Value, json};
use shell_simulator::route::{Nmea, Point};
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use terrain::{Fix, Lookahead, Status};
use vana::screens::ride::map::Zoom;
use vana_domain::ride::breadcrumb::{Breadcrumb, Crumb, Reported};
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

fn map_report(track: &Breadcrumb<'_>, zoom: Zoom) -> Value {
    let back = track.way_back();
    json!({
        "crumbs": track.crumbs().len(),
        "guide": track.guide().map(|g| json!({
            "at_start": g.at_start, "heading": g.heading, "bearing": g.bearing,
        })),
        "direct_m": back.map(|p| p.0),
        "trail_m": back.map(|p| p.1),
        "ahead_m": back.map(|_| zoom.reach().ahead_m() as u16),
    })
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
    let mut buffer = vec![Crumb::default(); 4096];
    let mut trail = Breadcrumb::new(&mut buffer);
    let mut zoom = Zoom::default();
    let receiver = Nmea::new(12 * 3600, (1, 1, 27));
    let mut gps = Acquisition::default();
    let mut trace = String::new();
    let mut first_fix = None;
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
        first_fix.get_or_insert(trace.len());
        writeln!(&mut trace, "{} SHOW", at + 900).unwrap();
        let fix = gps.snapshot(at).gps;
        engine.fix(Fix::from_e7(
            fix.latitude_e7.unwrap(),
            fix.longitude_e7.unwrap(),
            at,
        ));
        if trail.observe(Reported::fresh(&fix, at), at).unwrap().moved {
            zoom.observe_riding_at(fix.speed_mm_s.unwrap());
        }
        expected.push((
            terrain_report(&mut engine, &mut forecast, &pack),
            map_report(&trail, zoom),
        ));
    }
    assert!(expected.iter().any(|(r, _)| r["current"].is_object()));
    assert!(expected.iter().any(|(r, _)| r["upcoming"].is_object()));
    engine.lost();
    trail.observe(None, at + 8000);
    expected.push((
        terrain_report(&mut engine, &mut forecast, &pack),
        map_report(&trail, zoom),
    ));
    writeln!(&mut trace, "{} SHOW", at + 8000).unwrap();

    let home = replay(&trace, &path);
    trace.insert_str(first_fix.unwrap(), "1010 MOVE\n1020 MOVE\n");
    trace.insert_str(0, "0 OPTION AUTO_PAUSE OFF\n0 ACT\n");
    let map = replay(&trace, &path);
    assert_eq!(home.len(), expected.len());
    assert_eq!(map.len(), expected.len());
    // The demo card fills on the climb. Keep comparing the same trail on NOR.
    assert_eq!(map[0]["medium"], "emmc");
    let last = map.last().unwrap();
    assert_eq!(last["medium"], "internal");
    assert_eq!(last["startup"]["fallback"], "Full");
    assert!(
        map.iter()
            .any(|r| r["map"]["streets"].as_u64().unwrap() > 0)
    );
    for ((idle, active), (terrain, route)) in home.iter().zip(map).zip(expected) {
        let at = idle["at_ms"].as_u64().unwrap();
        assert_eq!(idle["terrain"], terrain, "at {at} ms");
        assert_eq!(active["page"], "map", "at {at} ms");
        assert_eq!(active["phase"], "recording", "at {at} ms");
        assert_eq!(active["active_ms"], at, "at {at} ms");
        assert!(active["fault"].is_null(), "at {at} ms");
        for (field, value) in route.as_object().unwrap() {
            assert_eq!(active["map"][field], *value, "map {field} at {at} ms");
        }
        for (field, value) in terrain.as_object().unwrap() {
            if !matches!(field.as_str(), "loads" | "pinned" | "progress") {
                assert_eq!(active["terrain"][field], *value, "{field} at {at} ms");
            }
        }
    }
}

fn replay(trace: &str, path: &str) -> Vec<Value> {
    let mut child = Command::new(blood_sim())
        .args(["-", "--ride", "--terrain", path, "--internal", "@blank"])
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
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
