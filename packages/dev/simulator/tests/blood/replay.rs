use crate::blood_sim;
use firmware_services::trace::{self, Event};
use serde_json::{Value, json};
use shell_simulator::trace::{blood, surgery};
use std::process::Command;

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn all_rust_ride_readings_and_transitions_match_at_the_recorded_pass() {
    for (name, shown, states) in [
        ("laps-and-a-menu", 84, 4),
        ("power-dropout-after-descent", 210, 5),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_trace"))
            .args(["blood", &format!("tests/traces/{name}.trace"), "--json"])
            .env("BLOOD_SIM", blood_sim())
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&run.stdout).unwrap();
        assert!(run.status.success(), "{name}: {report}");
        assert_eq!(report["differences"], json!({}));
        assert_eq!(report["compared"]["ride"], states);
        for field in ["time", "speed", "power", "hr", "cad", "dist", "grade"] {
            assert_eq!(report["compared"][field], shown, "{name} {field}");
        }
        assert_eq!(report["coverage"]["settings_replayed"], false);
        assert_eq!(report["coverage"]["unsupported"]["Settings::load"], 1);
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn an_empty_comparison_a_lost_block_and_a_wrong_recording_each_fail() {
    let header = trace::Header {
        build: [0; 20],
        device: "c606",
        boot: 1,
        terrain: trace::origin::Found::Absent,
    };
    let compare = |events: &[Event<'_>]| {
        let bytes = surgery::encode(&header, events.iter().cloned());
        blood::compare(&bytes, blood_sim()).unwrap()
    };
    let pass = Event::Pass { now_ms: 10 };
    assert!(!compare(&[pass]).matched());
    let lost = Event::Lost {
        blocks: 1,
        bytes: 42,
    };
    assert!(!compare(&[pass, lost, Event::RideState("ready")]).matched());
    let omitted = Event::TooLarge {
        capability: 1,
        operation: 2,
    };
    assert!(!compare(&[pass, omitted, Event::RideState("ready")]).matched());
    let wrong = compare(&[pass, Event::RideState("recording")]);
    assert!(!wrong.matched());
    assert_eq!(
        json!(wrong)["differences"]["ride"],
        json!({"count":1,"first_ms":10,"recorded":"recording","blood":"ready"})
    );
}
