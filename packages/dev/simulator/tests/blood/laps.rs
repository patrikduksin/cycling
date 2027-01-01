use crate::{LapStart, blood_sim, models, rides};
use std::{env, fs, process::Command};

fn check(trace: &str, args: &[&str], expected: &[(u64, LapStart)]) {
    let dir = env::temp_dir().join(format!("blood-{trace}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let slots = dir.join("slots");
    let fit = dir.join("ride.fit");
    let result = Command::new(blood_sim())
        .arg(format!("../../firmware/blood/scenarios/{trace}.trace"))
        .args(args)
        .arg("--save")
        .arg(&slots)
        .arg("--fit")
        .arg(&fit)
        .output();
    let journal = fs::read(slots);
    let bytes = fs::read(fit);
    fs::remove_dir_all(&dir).unwrap();
    let output = result.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rides = rides::read(&journal.unwrap());
    let recorded = rides.last().unwrap();
    let laps: Vec<_> = recorded
        .samples()
        .filter_map(|s| Some((s.active_ms, s.lap?)))
        .collect();
    assert_eq!(laps, expected);
    assert_eq!(
        bytes.unwrap(),
        recorded.fit(&models::C606.product, None).unwrap()
    );
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn saved_lap_boundaries() {
    use LapStart::*;
    check("loop", &[], &[(10, Ride), (72000, Position)]);
    let laps = [(10, Ride), (20000, Distance), (24000, Manual)];
    check("laps", &[], &laps);
    check("laps", &["--ride", "--internal", "@blank"], &laps);
    check(
        "today",
        &["--ride", "--card", "@training"],
        &[(10, Ride), (70000, Step)],
    );
}
