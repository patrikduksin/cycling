use crate::blood_sim;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use vana_domain::ride::{
    climb::{Climbs, Summary},
    log::Sample,
    metrics::{Gradient, Odometer, Power3s},
    totals::Totals,
};

pub(super) fn summary(value: Option<Summary>) -> Value {
    let Some(s) = value else { return Value::Null };
    json!({
        "start_mm": s.start_mm, "start_altitude_dm": s.start_altitude_dm,
        "gain_dm": s.gain_dm, "length_mm": s.length_mm, "time_ms": s.time_ms,
        "steepest_tenths": s.steepest_tenths,
    })
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn pressure_and_wheel_on_a_six_percent_hill() {
    let mut trace = String::from("0 ACT\n20 MOVE\n30 MOVE\n");
    let mut odo = Odometer::new();
    let mut totals = Totals::new();
    let mut grade = Gradient::new();
    let mut power = Power3s::new();
    let mut climbs = Climbs::NONE;
    let mut expected = Vec::new();
    let mut now = 0;
    while odo.distance_mm() < 4_300_000 {
        let (speed, watts) = match odo.distance_mm() {
            ..1_000_000 => (8333, 180),
            1_000_000..2_510_000 => (3889, 260),
            _ => (11111, 60),
        };
        now += 1000;
        let step = odo.step(now, Some(speed)).unwrap();
        let m = odo.distance_mm() as f64 / 1000.0;
        let up = (m - 1000.0).clamp(0.0, 1500.0);
        let down = (m - 2500.0).clamp(0.0, 1500.0);
        let height = 600.0 + (up - down) * 0.06;
        let p = (10132500.0 * (1.0 - 0.0000225577 * height).powf(5.25588)) as u32;
        writeln!(trace, "{} PRESSURE {p} 2000", now - 10).unwrap();
        writeln!(trace, "{now} WHEEL {speed}\n{now} POWER {watts}").unwrap();
        grade.update(Some(p), odo.distance_mm(), Some(speed));
        let power_3s = power.update(now, Some(watts));
        totals.add(step.elapsed_ms, step.distance_mm, &Sample::new(), Some(p));
        let event = climbs.add(step.elapsed_ms, step.distance_mm, totals.altitude_dm());
        if event.is_some() || now % 15000 == 0 || odo.distance_mm() >= 4_300_000 {
            writeln!(trace, "{now} SHOW").unwrap();
            expected.push(json!({
                "at_ms": now, "page": "climb", "phase": "recording",
                "altitude_dm": totals.altitude_dm(), "ascent_dm": totals.ascent_dm(),
                "descent_dm": totals.descent_dm(),
                "gradient_tenths": grade.tenths(), "power_3s_w": power_3s,
                "climb": summary(climbs.climbing()), "last_climb": summary(climbs.last_climb()),
                "vam_m_h": climbs.vam_m_h(),
            }));
        }
    }
    assert!(climbs.last_climb().unwrap().gain_dm > 800);
    let mut sim = Command::new(blood_sim())
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    sim.stdin
        .take()
        .unwrap()
        .write_all(trace.as_bytes())
        .unwrap();
    let output = sim.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(text.lines().count(), expected.len());
    for (line, row) in text.lines().zip(expected) {
        let actual: Value = serde_json::from_str(line).unwrap();
        for (key, value) in row.as_object().unwrap() {
            assert_eq!(actual.get(key), Some(value), "{key} at {} ms", row["at_ms"]);
        }
    }
}
