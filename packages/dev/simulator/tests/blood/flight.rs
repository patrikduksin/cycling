use crate::blood_sim;
use device_api::ant::LinkState;
use firmware_services::trace::{self, End, Event};
use shell_simulator::trace::world::{self, World};
use shell_simulator::trace::{blood, secret, timeline};
use std::fmt::Write as _;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::{env, fs, process::Command};

fn record(script: &str) -> Vec<u8> {
    record_with(script, &["--ride"])
}

fn record_with(script: &str, flags: &[&str]) -> Vec<u8> {
    let dir = env::temp_dir().join(format!(
        "blood-trace-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let script_path = dir.join("script");
    let trace_path = dir.join("ride.trace");
    fs::write(&script_path, script).unwrap();
    let plain = Command::new(blood_sim())
        .arg(&script_path)
        .args(flags)
        .output()
        .unwrap();
    let tracked = Command::new(blood_sim())
        .arg(&script_path)
        .args(flags)
        .arg("--write-trace")
        .arg(&trace_path)
        .output()
        .unwrap();
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    assert!(
        tracked.status.success(),
        "{}",
        String::from_utf8_lossy(&tracked.stderr)
    );
    assert_eq!(tracked.stdout, plain.stdout);
    let bytes = fs::read(&trace_path).unwrap();
    assert_eq!(
        fs::metadata(&trace_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::remove_dir_all(dir).unwrap();
    bytes
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn first_press_after_a_late_trace_start_has_the_same_wake_policy() {
    for prelude in [
        "31750 ACTIVITY",
        "100 IDLE 0 10",
        "0 TICK",
        "31300 IDLE 1 10",
    ] {
        let bytes = record(&format!(
            "{prelude}\n31920 TRACE START\n32000 WHEEL 9100\n33500 ACT\n34700 ACT\n35800 SHOW\n"
        ));
        let cmp = blood::compare(&bytes, blood_sim()).unwrap();
        assert!(cmp.matched(), "after {prelude}: {cmp}");
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn a_late_capture_records_both_automatic_pause_policies() {
    for mode in ["OFF", "ON"] {
        let bytes = record(&format!(
            "0 AUTO {mode}\n100 TRACE START\n200 ACT\n300 WHEEL 0\n2400 SHOW\n"
        ));
        let cmp = blood::compare(&bytes, blood_sim()).unwrap();
        assert!(cmp.matched(), "AUTO {mode}: {cmp}");
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn recording_between_odometer_ticks_keeps_the_existing_interval() {
    let bytes = record(
        "1010 AMBIENT 120\n1560 TRACE START\n1620 PRESSURE 10130000 2000\n\
         1630 WHEEL 9100\n1700 ACT\n3300 WHEEL 9900\n4000 PRESSURE 10129900 2000\n\
         5900 WHEEL 9300\n6410 ACT\n6520 BACK\n6610 ACT\n6750 SHOW\n",
    );
    let replay = blood::translate(&bytes).unwrap();
    assert!(!replay.script.contains("1010 AMBIENT 120"));
    let cmp = blood::compare(&bytes, blood_sim()).unwrap();
    assert!(cmp.matched(), "{cmp}");
    assert!(replay.checks.iter().filter(|c| c.shown.is_some()).count() >= 5);
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn ant_loss_clears_the_display_before_expiry_and_starts_a_new_generation() {
    let bytes = record(
        "0 ACT\n100 ANT_PAGE 120 0000000000000096\n200 ANT_PAGE 123 0000000000040100\n\
         1200 ANT_PAGE 123 0000000000080200\n1500 ANT_LOST 120\n2000 SHOW\n\
         2100 ANT_PAGE 120 0000000000000097\n2200 ANT_PAGE 123 00000000000C0300\n3000 SHOW\n",
    );
    let cmp = blood::compare(&bytes, blood_sim()).unwrap();
    assert!(cmp.matched(), "{cmp}");
    assert_eq!(cmp.coverage.inputs["ANT_LOST"], 1);
    let replay = blood::translate(&bytes).unwrap();
    assert!(replay.script.contains("1500 ANT_LOST 120\n"));
    let heart = replay
        .checks
        .iter()
        .filter_map(|check| Some((check.at_ms, timeline::field(check.shown.as_deref()?, "hr")?)));
    assert_eq!(
        heart.collect::<Vec<_>>(),
        [(0, "--"), (1000, "150"), (2000, "--"), (3000, "151")]
    );
    let mut links = Vec::new();
    let mut packets = Vec::new();
    for event in trace::decode(&bytes).unwrap().1 {
        let Event::Call(call) = event else { continue };
        match world::read(&call).unwrap() {
            World::AntLink {
                channel,
                snapshot: Some(s),
            } => {
                let id = s.selected.unwrap();
                if id.device_type == 120 {
                    links.push((call.now_ms, channel, s.link, s.generation));
                }
            }
            World::AntPacket(p) => packets.push((p.identity.device_type, p.generation)),
            _ => {}
        }
    }
    let channel = links[0].1;
    assert_eq!(
        links,
        [
            (100, channel, LinkState::Connected, 1),
            (1500, channel, LinkState::Disconnected, 2),
            (2100, channel, LinkState::Connected, 3),
        ]
    );
    assert_eq!(packets, [(120, 1), (123, 1), (123, 1), (120, 3), (123, 1)]);
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn companion_disconnect_and_uart_loss_are_replayed_at_the_fault_time() {
    // The bench simulator has a saved synthetic heart strap.
    let startup = "a50c6ff10410f10100000000960049f6a50c6ff10410f102000000009600cb2ea50c6ff10410f1032efb159c9a007f1f";
    for loss in ["RX a50c6ff1040117783400050400002eea", "RX LOSS"] {
        let script = format!(
            "100 RX {startup}\n3000 RX {startup}\n3010 ANT CONNECT HR\n\
             3011 RX a50c6ff104011778340005030000be6f\n3020 RX a50c6ff104788700000000000193939d\n\
             3050 ACT\n4050 SHOW\n4055 {loss}\n5055 SHOW\n"
        );
        let bytes = record_with(&script, &[]);
        let cmp = blood::compare(&bytes, blood_sim()).unwrap();
        assert!(cmp.matched(), "{cmp}");
        let replay = blood::translate(&bytes).unwrap();
        assert!(replay.script.contains("4055 ANT_LOST 120\n"));
        assert!(secret::secrets(&bytes).is_empty());
        for event in trace::decode(&bytes).unwrap().1 {
            match event {
                Event::Call(call) => {
                    let id = match world::read(&call).unwrap() {
                        World::AntLink {
                            snapshot: Some(s), ..
                        } => s.selected.unwrap(),
                        World::AntPacket(p) => p.identity,
                        _ => continue,
                    };
                    assert_eq!(
                        (id.device_type, id.device_number, id.transmission_type),
                        (120, 1, 1)
                    );
                }
                Event::Command(text) => assert!(matches!(text, "VANA AUTO OFF" | "VANA ACT")),
                _ => {}
            }
        }
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn blood_replays_its_own_display_and_controls() {
    let mut script = String::from("0 UTC 1793521800000\n0 SHOW\n50 ACT\n90 MOVE\n");
    for i in 1..=90 {
        let at = i * 1000;
        writeln!(script, "{at} WHEEL {}", 7400 + i * 20).unwrap();
        writeln!(script, "{at} HR {}", 120 + i % 45).unwrap();
        writeln!(script, "{at} POWER {}", 200 + i).unwrap();
        writeln!(script, "{at} CADENCE {}", 70 + i % 20).unwrap();
        if i % 15 == 0 {
            writeln!(script, "{at} SHOW").unwrap();
        }
    }
    script.push_str("91300 ACT\n91700 MOVE\n92100 ACT\n92500 SHOW\n");
    let bytes = record(&script);
    assert!(bytes.len() > 8192);
    let (header, events) = trace::decode(&bytes).unwrap();
    assert_eq!(header.device, "c606");
    assert_eq!(header.build, [0; 20]);
    let states = events
        .filter_map(|ev| match ev {
            Event::RideState(name) => Some(name),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(states, ["ready", "recording", "paused", "saved"]);
    let log = timeline::read(&bytes).unwrap();
    assert_eq!(log.end, End::Complete);
    assert_eq!(log.end_ms, 92500);
    assert!(log.passes >= 9250);
    let cmp = blood::compare(&bytes, blood_sim()).unwrap();
    let report = serde_json::to_value(&cmp).unwrap();
    assert!(cmp.matched(), "{report}");
    assert!(report["compared"]["power"].as_u64().unwrap() >= 89);
    assert!(cmp.coverage.unsupported.is_empty(), "{report}");
    let lost = &bytes[..bytes.len() - 1];
    assert_eq!(timeline::read(lost).unwrap().end, End::Torn);
    assert!(blood::translate(lost).is_err());
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn recording_excludes_private_commands() {
    let bytes = record(
        "0 WIFI JOIN WPA2 576f726b73686f70 636f727265637420686f727365\n50 SHOW\n150 WIFI DISCONNECT\n160 ANT_PAGE 40 515048304e454944\n200 SHOW\n",
    );
    assert!(secret::secrets(&bytes).is_empty());
    let printable = String::from_utf8_lossy(&bytes);
    for value in [
        "WIFI",
        "Workshop",
        "PH0NEID",
        "correct horse",
        "576f726b73686f70",
        "636f727265637420686f727365",
    ] {
        assert!(!printable.contains(value));
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn records_typed_edges_sensor_observations_and_clock_changes() {
    let bytes = record(
        "0 UTC 1793521800000\n0 SHOW\n50 BUTTON 2 1\n80 BUTTON 2 5\n\
         100 BATTERY 88 4050\n110 POWER_STATUS 3\n\
         120 PRESSURE 10130000 2130\n130 AMBIENT 1557\n\
         200 GPS_FIX 400000000 -80000000 1000 1 8000\n\
         300 ANT_PAGE 120 0000000000000096\n310 ANT_PAGE 11 1000005A0000F000\n\
         320 ANT_PAGE 122 0000000030313211\n330 ANT_PAGE 121 0100020003000400\n\
         340 ANT_PAGE 123 0000000003000400\n350 ANT_PAGE 40 3000000000000000\n\
         1200 GPS_FIX 400001000 -80000000 2000 0\n1300 GPS_LOST\n\
         1500 DOWN 100 175\n1600 UP\n1700 DOWN 110 175\n1800 TOUCH LOSS\n\
         2000 UTC 1793521805000\n3000 SHOW\n",
    );
    let cmp = blood::compare(&bytes, blood_sim()).unwrap();
    let report = serde_json::to_value(&cmp).unwrap();
    for (name, count) in [
        ("UTC", 2),
        ("BUTTON", 2),
        ("BATTERY", 1),
        ("POWER_STATUS", 1),
        ("PRESSURE", 1),
        ("AMBIENT", 1),
        ("GPS_FIX", 2),
        ("GPS_LOST", 1),
        ("ANT_PAGE", 6),
        ("DOWN", 2),
        ("UP", 1),
        ("TOUCH", 1),
    ] {
        assert_eq!(
            cmp.coverage.inputs.get(name),
            Some(&count),
            "{name} in {report}"
        );
    }
    assert!(cmp.matched(), "{report}");
    assert!(secret::secrets(&bytes).is_empty());
}
