use crate::{Kind, LapStart, blood_sim, rides};
use firmware_services::positioning::Acquisition;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use std::{env, fs};
use vana_domain::ride::breadcrumb::{Breadcrumb, Crumb, Reported, rebuild::Rebuild};

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn power_cut_keeps_the_original_start_for_return_and_position_laps() {
    let trace = include_str!("../../../../firmware/blood/scenarios/loop.trace").replace(
        "10000 NMEA",
        "8010 TICK\n8100 BOOT\n9000 OPTION AUTO_LAP START\n9000 ACT\n10000 NMEA",
    );
    for medium in [["--card", "@empty"], ["--internal", "@blank"]] {
        let path = env::temp_dir().join(format!("blood-continuation-{}", std::process::id()));
        let mut sim = Command::new(blood_sim())
            .args(["-", "--ride"])
            .args(medium)
            .arg("--save")
            .arg(&path)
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
        let rides = rides::read(&fs::read(&path).unwrap());
        fs::remove_file(path).unwrap();
        let [old, new] = rides.as_slice() else {
            panic!("expected two rides")
        };
        assert_eq!(old.kinds().last(), Some(&Kind::Recovered));
        assert_eq!(new.kinds().last(), Some(&Kind::Finish));

        let mut crumbs = vec![Crumb::default(); 4096];
        let mut trail = Breadcrumb::new(&mut crumbs);
        let upper = old.entries.len();
        let mut rebuild = Rebuild::new(old.id, upper);
        while !rebuild.caught_up(upper) {
            rebuild.step(&mut trail, upper, 8, |i| Some(old.entries[i]));
        }
        rebuild.settle(
            &mut trail,
            new.samples()
                .find(|s| s.location_e7.is_some())
                .unwrap()
                .utc_ms,
        );
        trail.end_replay();
        let mut gps = Acquisition::default();
        let text = String::from_utf8(output.stdout).unwrap();
        let mut rows = text.lines();
        let mut passes = Vec::new();
        for line in trace
            .lines()
            .skip_while(|line| !line.starts_with("10000 NMEA"))
        {
            let (time, event) = line.split_once(' ').unwrap();
            let at = time.parse::<u64>().unwrap();
            if let Some(sentence) = event.strip_prefix("NMEA ") {
                gps.ingest(at, format!("{sentence}\r\n").as_bytes(), 0, 0);
                trail.observe(Reported::fresh(&gps.snapshot(at).gps, at), at);
                if trail.take_pass() {
                    passes.push(at - 9000);
                }
            } else if event == "SHOW" && at <= 74000 {
                let row: Value = serde_json::from_str(rows.next().unwrap()).unwrap();
                let (direct, along) = trail.way_back().unwrap();
                let map = &row["map"];
                assert_eq!(map["direct_m"], direct, "{medium:?} at {at}");
                assert_eq!(map["trail_m"], along);
                assert_eq!(map["crumbs"], trail.crumbs().len());
                let guide = trail.guide().unwrap();
                assert_eq!(
                    map["guide"],
                    json!({
                        "at_start": guide.at_start, "heading": guide.heading, "bearing": guide.bearing
                    })
                );
                assert_eq!(row["laps"], passes.len());
            }
        }
        assert_eq!(passes, [63000]);
        let laps: Vec<_> = new
            .samples()
            .filter(|s| s.lap == Some(LapStart::Position))
            .map(|s| s.active_ms)
            .collect();
        assert_eq!(laps, passes);
    }
}
