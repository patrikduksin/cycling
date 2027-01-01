use crate::blood_sim;
use firmware_services::{
    gps::Parser,
    network_time::{Anchor, Source, offered},
};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn rmc_clock_matches_the_receiver_and_source_policy() {
    let mut parser = Parser::default();
    let mut held = None;
    let mut trace = String::new();
    let mut expected = Vec::new();
    for (at, time, date) in [
        (0, "000000", "230394"),
        (100, "235959.500", "311226"),
        (1100, "000000.500", "010127"),
        (2100, "000000.500", "010127"),
        (3100, "000000.500", "010127"),
        (3200, "000002.600", "010127"),
        (3300, "000002.700", "060180"),
        (3400, "000000", "010127"),
        (3410, "000001", "010127"),
        (3420, "000001.750", "010127"),
        (3900, "000000.500", "010127"),
        (4400, "000001", "010127"),
        (4900, "000001.999", "010127"),
        (5400, "000003.001", "010127"),
        (5900, "000003.501", "311279"),
    ] {
        let body = format!("GNRMC,{time},A,0000.000,N,00000.000,E,12,,{date},,,A");
        let sum = body.bytes().fold(0, |sum, b| sum ^ b);
        write!(trace, "{at} GPS UART ").unwrap();
        for byte in format!("${body}*{sum:02X}\r\n").bytes() {
            parser.push(byte, at);
            write!(trace, "{byte:02x}").unwrap();
        }
        writeln!(trace, "\n{at} SHOW").unwrap();
        if let Some(utc) = parser.snapshot(at).utc_ms {
            held = offered(held, Anchor::new(Source::Gnss, utc, at));
        }
        expected.push((at, held.map(|clock| clock.at(at).unix_ms)));
    }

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
    for (line, (at, utc)) in text.lines().zip(expected) {
        let row: Value = serde_json::from_str(line).unwrap();
        assert_eq!(row["at_ms"], at);
        assert_eq!(row.get("utc_ms"), Some(&json!(utc)), "{at} ms");
    }
}
