//! Replay the same ride on VANA and, with BLOOD_SIM set, the native Blood simulator.
use device_api::input::Role;
use serde_json::{Value, json};
use shell_simulator::ant::device_type::{HEART_RATE, POWER};
use shell_simulator::trace::timeline::field;
use shell_simulator::{models, rides, sim::Sim};
use std::process::Command;
use std::{env, fs};
use vana_domain::ride::log::{Kind, LapStart, SLOT_SIZE};

const TRACE: &str = "../../firmware/blood/scenarios/reference.trace";

fn snapshot(sim: &mut Sim, at: u64) -> Value {
    let (ok, status) = sim.command("RIDE STATUS");
    assert_eq!(ok, "OK");
    let phase = match (sim.vana_page(), field(&status, "state").unwrap()) {
        ("home", "ready") => "home",
        ("ride", state @ ("recording" | "paused")) => state,
        ("end_ride", "paused") => "confirm",
        ("ride_done", "saved") => "done",
        _ => panic!("{at}: {status}"),
    };
    let number = |name| field(&status, name).unwrap().parse::<u64>().unwrap();
    let mut row = json!({
        "at_ms": at, "phase": phase, "active_ms": number("active_ms"), "rides": number("rides")
    });
    if phase == "recording" {
        let screen = sim.screen();
        for (key, label) in [
            ("heart_bpm", "HEART BPM"),
            ("power_w", "PWR 3S W"),
            ("cadence_rpm", "CAD RPM"),
        ] {
            row[key] = match screen.field(label).unwrap().as_str() {
                "--" => Value::Null,
                n => json!(n.parse::<u16>().unwrap()),
            };
        }
    } else {
        // The recorders can flush full batches at different times during a ride.
        row["slots"] = json!(number("slot"));
    }
    row
}

#[test]
fn reference_ride() {
    let mut sim = Sim::on(models::C606).boot();
    let heart = sim.ant_sensor(HEART_RATE, 1).identity;
    let power = sim.ant_sensor(POWER, 2).identity;
    sim.pair(&["HEART RATE", "POWER METER"]);
    // Let the pairing readings expire. Only the trace sends pages from here.
    sim.ant_sensor(HEART_RATE, 1).silent = true;
    sim.ant_sensor(POWER, 2).silent = true;
    sim.advance(4000);
    let start = sim.now();
    let mut rows = Vec::new();
    let mut cadence = None;
    for line in fs::read_to_string(TRACE).unwrap().lines() {
        let (at, command) = line.split_once(' ').unwrap();
        let at = at.parse::<u64>().unwrap();
        sim.advance(start + at - sim.now());
        let now = sim.device.clock_ms();
        let mut send = |sensor, page| {
            let ant = &mut sim.device.sim_mut().ant;
            assert!(ant.tick_hearing(now, [(sensor, page)]).is_empty());
        };
        match command.split_once(' ').unwrap_or((command, "")) {
            ("ACT", "") => sim.report(Role::Act),
            ("BACK", "") => sim.report(Role::Back),
            ("SHOW", "") => rows.push(snapshot(&mut sim, at)),
            ("HR", bpm) => send(heart, [0, 0, 0, 0, 0, 0, 0, bpm.parse().unwrap()]),
            // One ANT+ power-only page carries both readings.
            ("CADENCE", rpm) => cadence = Some((at, rpm.parse().unwrap())),
            ("POWER", watts) => {
                let (measured, rpm) = cadence.take().unwrap();
                assert_eq!(at, measured);
                let [lo, hi] = watts.parse::<u16>().unwrap().to_le_bytes();
                send(power, [0x10, 1, 0xff, rpm, lo, hi, lo, hi]);
            }
            _ => panic!("{line}"),
        }
        sim.device.close_rest();
    }
    assert!(cadence.is_none());
    let phases: Vec<_> = rows
        .iter()
        .map(|r| json!([r["phase"], r["active_ms"]]))
        .collect();
    assert_eq!(
        json!(phases),
        json!([
            ["home", 0],
            ["recording", 1200],
            ["recording", 2300],
            ["recording", 3200],
            ["recording", 5600],
            ["paused", 5800],
            ["confirm", 5800],
            ["paused", 5800],
            ["recording", 7000],
            ["paused", 7400],
            ["confirm", 7400],
            ["done", 7400]
        ])
    );
    let readings = |r: &Value| json!([r["heart_bpm"], r["power_w"], r["cadence_rpm"]]);
    assert_eq!(readings(&rows[1]), json!([null, null, null]));
    assert_eq!(readings(&rows[2]), json!([147, 215, 87]));
    assert_eq!(readings(&rows[4]), json!([null, null, null]));

    let rides = sim.rides();
    let [ride] = rides.as_slice() else {
        panic!("expected one Rust ride")
    };
    use Kind::*;
    assert_eq!(
        ride.kinds(),
        [
            Start, Samples, Samples, Pause, Resume, Samples, Pause, Finish
        ]
    );
    assert_eq!(ride.samples().count(), 8);
    assert_eq!(ride.samples().nth(3).unwrap().lap, Some(LapStart::Manual));
    let laps = ride
        .samples()
        .filter(|s| s.lap == Some(LapStart::Manual))
        .count();
    rows.last_mut().unwrap()["laps"] = json!(laps);
    if let Some(binary) = env::var_os("BLOOD_SIM") {
        compare_blood(binary, rows, ride);
    }
}

fn compare_blood(binary: std::ffi::OsString, rows: Vec<Value>, ride: &rides::Ride) {
    let dir = env::temp_dir().join(format!("blood-ride-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("ride.bin");
    let output = Command::new(binary)
        .args([TRACE, "--save"])
        .arg(&path)
        .output();
    let bytes = fs::read(&path);
    fs::remove_dir_all(dir).unwrap();
    let output = output.expect("run BLOOD_SIM");
    assert!(output.status.success(), "{}", output.status);
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.lines().count(), rows.len());
    for (line, row) in text.lines().zip(rows) {
        let actual: Value = serde_json::from_str(line).unwrap();
        for (key, expected) in row.as_object().unwrap() {
            let at = &row["at_ms"];
            assert_eq!(actual.get(key), Some(expected), "{key} at {at} ms");
        }
    }

    let bytes = bytes.unwrap();
    assert_eq!(bytes.len(), ride.entries.len() * SLOT_SIZE);
    let rides = rides::read(&bytes);
    let [saved] = rides.as_slice() else {
        panic!("expected one Blood ride")
    };
    assert_eq!(saved.kinds(), ride.kinds());
    for (actual, expected) in saved.entries.iter().zip(&ride.entries) {
        assert_eq!(actual.sequence, expected.sequence);
        assert_eq!(actual.active_ms, expected.active_ms);
    }
    let fields = |s: &vana_domain::ride::log::Sample| {
        (
            s.active_ms,
            s.heart_bpm,
            s.cadence_tenths,
            s.power_watts,
            s.lap,
        )
    };
    let expected: Vec<_> = ride.samples().map(fields).collect();
    assert_eq!(expected.len(), 8);
    assert_eq!(saved.samples().map(fields).collect::<Vec<_>>(), expected);
}
