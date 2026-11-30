//! Harness scenarios: JSON steps run in order over one harness session, with
//! a report in `.local/harness/runs/<id>/report.json` and a compact line on
//! stdout. Steps: `command` (read-only, or a temporary DISPLAY or BRIGHTNESS;
//! `expect` checks reply fields), `wait` (poll a read-only command until
//! `equals` holds), `input` (a button, tap, hold, swipe or drag, or raw
//! `events`), `capture` (1..4 frames as PNGs), `delay` and `restart`. The
//! preferences a run may change are restored at its end, and checked.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::Result;
use crate::harness::{Event, Fields, Harness};

const READ_ONLY: [&str; 19] = [
    "HELP",
    "INFO",
    "STATUS",
    "POSITION",
    "INPUT",
    "BATTERY",
    "TIME",
    "SETTINGS",
    "ACTIVITY",
    "WIFI",
    "BLE",
    "STORAGE",
    "ANT",
    "MMC",
    "SOUND",
    "GNSS",
    "PRESSURE",
    "MOTION",
    "COMPANION",
];

pub fn recipe(name: &str) -> Option<Value> {
    match name {
        "input-screen" => Some(json!({"steps": [
            {"op": "command", "command": "INPUT"},
            {"op": "input", "gesture": "tap", "x": 30, "y": 30},
            {"op": "input", "gesture": "hold", "x": 40, "y": 40, "duration_ms": 500},
            {"op": "input", "gesture": "swipe", "x": 20, "y": 20, "to_x": 100, "to_y": 120},
            {"op": "input", "gesture": "button", "button": 0, "repeat": 2},
            {"op": "capture", "count": 1},
            {"op": "command", "command": "INPUT"}]})),
        "frames" => Some(json!({"steps": [{"op": "capture", "count": 4, "interval_ms": 250}]})),
        _ => None,
    }
}

fn read_only(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    (words.len() == 1 && READ_ONLY.contains(&words[0]))
        || matches!(
            command,
            "RIDE SENSORS" | "RADAR SENSORS" | "ANT DEVICES" | "GNSS DIAG"
        )
}

fn temporary(command: &str) -> bool {
    match command.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["DISPLAY", color] => color.len() <= 4 && u16::from_str_radix(color, 16).is_ok(),
        ["BRIGHTNESS", level] => level.parse::<u8>().is_ok_and(|level| level <= 100),
        _ => false,
    }
}

fn int(step: &Value, key: &str, default: i64) -> Result<i64> {
    match step.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_i64()
            .ok_or(format!("{key} must be a whole number")),
    }
}

/// The events of an input step, checked: ordered offsets, touch down before move or up.
pub fn events(step: &Value) -> Result<Vec<Event>> {
    let events: Vec<Event> = if let Some(raw) = step.get("events") {
        raw.as_array()
            .ok_or("events must be a list")?
            .iter()
            .map(|event| {
                Ok(Event {
                    at_ms: event["at_ms"]
                        .as_u64()
                        .ok_or("at_ms must be a whole number")? as u32,
                    event: event["event"]
                        .as_str()
                        .ok_or("event must be text")?
                        .to_owned(),
                })
            })
            .collect::<Result<_>>()?
    } else {
        let gesture = step.get("gesture").and_then(Value::as_str).unwrap_or("tap");
        let swipe = matches!(gesture, "swipe" | "drag");
        let duration = int(step, "duration_ms", if swipe { 300 } else { 100 })? as u32;
        let (x, y) = (int(step, "x", 0)?, int(step, "y", 0)?);
        match gesture {
            "button" => (0..int(step, "repeat", 1)?)
                .map(|index| Event {
                    at_ms: index as u32 * duration,
                    event: format!("BUTTON {}", int(step, "button", 0).unwrap_or(0)),
                })
                .collect(),
            "tap" | "hold" => vec![
                Event {
                    at_ms: 0,
                    event: format!("DOWN {x} {y}"),
                },
                Event {
                    at_ms: duration,
                    event: "UP".into(),
                },
            ],
            _ if swipe => {
                let (tx, ty) = (int(step, "to_x", 0)?, int(step, "to_y", 0)?);
                let mut events = vec![Event {
                    at_ms: 0,
                    event: format!("DOWN {x} {y}"),
                }];
                events.extend((1..=8).map(|i| Event {
                    at_ms: duration * i / 8,
                    event: format!(
                        "MOVE {} {}",
                        x + (tx - x) * i64::from(i) / 8,
                        y + (ty - y) * i64::from(i) / 8
                    ),
                }));
                events.push(Event {
                    at_ms: duration + 10,
                    event: "UP".into(),
                });
                events
            }
            other => return Err(format!("unknown gesture {other}")),
        }
    };
    if !(1..=64).contains(&events.len()) {
        return Err("an input step has 1..64 events".into());
    }
    let (mut previous, mut held) = (0, false);
    for event in &events {
        if event.at_ms < previous || event.at_ms > 30_000 {
            return Err("event offsets are ordered, in 0..30000 ms".into());
        }
        previous = event.at_ms;
        let words: Vec<&str> = event.event.split_whitespace().collect();
        let arguments = match words.first() {
            Some(&"BUTTON") => 1,
            Some(&("DOWN" | "MOVE")) => 2,
            Some(&("UP" | "CANCEL")) => 0,
            _ => return Err(format!("unsupported input event {}", event.event)),
        };
        if words.len() != arguments + 1 || words[1..].iter().any(|w| w.parse::<u32>().is_err()) {
            return Err(format!("invalid event arguments: {}", event.event));
        }
        match words[0] {
            "DOWN" if held => return Err("a second touch down".into()),
            "DOWN" => held = true,
            "MOVE" | "UP" if !held => return Err("a touch move or up without down".into()),
            "UP" | "CANCEL" => held = false,
            _ => {}
        }
    }
    if held {
        return Err("a sequence ends with touch up or cancel".into());
    }
    Ok(events)
}

/// Refuse a scenario before any device opens.
pub fn preflight(scenario: &Value) -> Result<()> {
    let steps = scenario["steps"].as_array().ok_or("a scenario has steps")?;
    if !(1..=256).contains(&steps.len()) {
        return Err("a scenario has 1..256 steps".into());
    }
    for step in steps {
        match step["op"].as_str().unwrap_or("") {
            "command" | "wait" => {
                let command = step["command"]
                    .as_str()
                    .ok_or("a command step names its command")?;
                if !(read_only(command) || step["op"] == "command" && temporary(command)) {
                    return Err(format!(
                        "{command} is not a read-only or temporary display/brightness command; persistent changes have their own protected tasks"
                    ));
                }
                let timeout = step
                    .get("timeout_s")
                    .and_then(Value::as_f64)
                    .unwrap_or(10.0);
                if step["op"] == "wait" && !(timeout > 0.0 && timeout <= 120.0) {
                    return Err("a wait timeout is 0..120 s".into());
                }
            }
            "input" => {
                events(step)?;
            }
            "capture" => {
                let (count, interval) = (int(step, "count", 1)?, int(step, "interval_ms", 250)?);
                if !(1..=4).contains(&count) || !(100..=10_000).contains(&interval) {
                    return Err("a capture is 1..4 frames at 100..10000 ms intervals".into());
                }
            }
            "delay" => {
                let seconds = step["seconds"]
                    .as_f64()
                    .ok_or("a delay names its seconds")?;
                if !(0.0..=60.0).contains(&seconds) {
                    return Err("a delay is 0..60 s".into());
                }
            }
            "restart" => {}
            other => {
                return Err(format!(
                    "unknown step op {other:?}: command, wait, input, capture, delay or restart"
                ));
            }
        }
    }
    Ok(())
}

fn step(harness: &mut Harness, step: &Value, index: usize, output: &Path) -> Result<Value> {
    match step["op"].as_str().unwrap() {
        "command" => {
            let result = harness.command(step["command"].as_str().unwrap(), &["OK"])?;
            for (key, expected) in step
                .get("expect")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let expected = expected
                    .as_str()
                    .map_or_else(|| expected.to_string(), str::to_owned);
                if result.get(key) != Some(&expected) {
                    return Err(format!(
                        "{key} is {:?}, expected {expected}",
                        result.get(key)
                    ));
                }
            }
            Ok(json!(result))
        }
        "wait" => {
            let equals: Vec<(String, String)> = step["equals"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_owned),
                    )
                })
                .collect();
            let condition: Vec<(&str, &str)> = equals
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let timeout = Duration::from_secs_f64(
                step.get("timeout_s")
                    .and_then(Value::as_f64)
                    .unwrap_or(10.0),
            );
            Ok(json!(harness.wait(
                step["command"].as_str().unwrap(),
                &condition,
                timeout,
                false
            )?))
        }
        "input" => Ok(json!(harness.inject(&events(step)?, Duration::ZERO)?)),
        "capture" => {
            let (count, interval) = (
                int(step, "count", 1)? as u32,
                int(step, "interval_ms", 250)? as u32,
            );
            Ok(json!(harness.capture(
                count,
                interval,
                output,
                &format!("step-{index}-frame-"),
                1
            )?))
        }
        "delay" => {
            harness.delay(step["seconds"].as_f64().unwrap())?;
            Ok(json!({}))
        }
        "restart" => harness.restart(),
        _ => unreachable!("preflight refuses other ops"),
    }
}

/// Put back the preferences a run may have changed, and check them.
fn restore(harness: &mut Harness, original: &Fields) -> Result<&'static str> {
    let actual = harness.await_ready()?;
    let get = |fields: &Fields, key: &str| fields.get(key).cloned().unwrap_or_default();
    if get(&actual, "brightness") != get(original, "brightness") {
        harness.command(
            &format!("BRIGHTNESS {}", get(original, "brightness")),
            &["OK"],
        )?;
    }
    if get(&actual, "timezone") != get(original, "timezone") {
        harness.command(&format!("TIMEZONE {}", get(original, "timezone")), &["OK"])?;
    }
    if ["dim_timeout", "dim_brightness"]
        .iter()
        .any(|key| get(&actual, key) != get(original, key))
    {
        let idle = format!(
            "IDLE {} {}",
            get(original, "dim_timeout"),
            get(original, "dim_brightness")
        );
        harness.command(&idle, &["OK"])?;
    }
    let actual = harness.command("SETTINGS", &["OK"])?;
    for key in ["brightness", "timezone", "dim_timeout", "dim_brightness"] {
        if get(&actual, key) != get(original, key) {
            return Err(format!("the {key} preference was not restored"));
        }
    }
    Ok("verified")
}

/// Run `scenario` and write its report; the result is the compact report.
pub fn run(harness: &mut Harness, scenario: &Value, output: &Path) -> Value {
    let started = Instant::now();
    let mut report = json!({
        "version": 1,
        "run_id": output.file_name().map(|name| name.to_string_lossy().into_owned()),
        "status": "running",
        "report": output.join("report.json").display().to_string(),
        "scenario": scenario,
        "limits": [
            "Synthetic input does not verify physical sensing.",
            "Submitted pixels do not verify the panel.",
        ],
    });
    let mut steps = Vec::new();
    let mut original = None;
    let outcome = (|| -> Result<()> {
        report["build"] = json!(harness.command("INFO", &["OK"])?);
        original = Some(harness.command("SETTINGS", &["OK"])?);
        let caps = harness.command("HARNESS CAPS", &["OK"])?;
        harness.boot = caps.get("boot").cloned();
        for needed in ["input", "capture"] {
            let used = scenario["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["op"] == needed);
            if used && caps.get(needed).map(String::as_str) != Some("supported") {
                return Err(format!(
                    "{needed} is {} in this build",
                    caps.get(needed).map_or("unsupported", String::as_str)
                ));
            }
        }
        if caps.get("input").map(String::as_str) == Some("supported") {
            harness.open_session()?;
        }
        report["capabilities"] = json!(caps);
        for (index, entry) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let at = Instant::now();
            let done = step(harness, entry, index, output);
            let mut record =
                json!({"index": index, "op": entry["op"], "elapsed_s": at.elapsed().as_secs_f64()});
            match done {
                Ok(result) => {
                    record["status"] = json!("pass");
                    record["result"] = result;
                    steps.push(record);
                }
                Err(error) => {
                    record["status"] = json!("fail");
                    record["error"] = json!(error);
                    steps.push(record);
                    return Err(error);
                }
            }
        }
        report["final_status"] = json!(harness.command("STATUS", &["OK"])?);
        Ok(())
    })();
    report["status"] = json!(if outcome.is_ok() { "pass" } else { "fail" });
    if let Err(error) = outcome {
        report["error"] = json!(error);
    }
    let mut cleanup = json!({});
    if let Err(error) = harness.close() {
        cleanup["session"] = json!(format!(
            "uncertain; the device's lease expiry cancels held input: {error}"
        ));
        report["status"] = json!("inconclusive");
    }
    if let Some(original) = &original {
        cleanup["preferences"] = match restore(harness, original) {
            Ok(done) => json!(done),
            Err(error) => {
                report["status"] = json!("inconclusive");
                json!(format!(
                    "uncertain; inspect before retrying a mutation: {error}"
                ))
            }
        };
    }
    report["cleanup"] = cleanup;
    report["steps"] = Value::Array(steps);
    report["protocol_requests"] = json!(harness.requests);
    report["elapsed_s"] = json!(started.elapsed().as_secs_f64());
    let path = output.join("report.json");
    let _ = std::fs::write(&path, serde_json::to_string_pretty(&report).unwrap());
    let compact_steps: Vec<Value> = report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| {
            let mut kept = json!({"index": step["index"], "op": step["op"], "status": step["status"], "elapsed_s": step["elapsed_s"]});
            if let Some(error) = step.get("error") {
                kept["error"] = error.clone();
            }
            kept
        })
        .collect();
    let mut compact = json!({});
    for key in [
        "version",
        "run_id",
        "status",
        "elapsed_s",
        "protocol_requests",
        "report",
        "error",
        "cleanup",
    ] {
        if let Some(value) = report.get(key) {
            compact[key] = value.clone();
        }
    }
    compact["steps"] = Value::Array(compact_steps);
    compact
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swipe_becomes_down_eight_moves_and_up() {
        let events =
            events(&json!({"gesture": "swipe", "x": 0, "y": 0, "to_x": 80, "to_y": 16})).unwrap();
        assert_eq!(events.len(), 10);
        assert_eq!(events[1].event, "MOVE 10 2");
        assert_eq!((events[9].at_ms, events[9].event.as_str()), (310, "UP"));
    }

    #[test]
    fn preflight_refuses_persistent_changes_and_unknown_ops() {
        let scenario = |step: Value| json!({"steps": [step]});
        assert!(
            preflight(&scenario(
                json!({"op": "command", "command": "BRIGHTNESS 40"})
            ))
            .is_ok()
        );
        assert!(preflight(&scenario(json!({"op": "command", "command": "SAVE"}))).is_err());
        assert!(
            preflight(&scenario(
                json!({"op": "wait", "command": "DISPLAY f800", "equals": {}})
            ))
            .is_err()
        );
        assert!(preflight(&scenario(json!({"op": "fixture", "command": "BLE LOSS"}))).is_err());
        assert!(
            preflight(&scenario(
                json!({"op": "input", "events": [{"at_ms": 0, "event": "UP"}]})
            ))
            .is_err()
        );
        assert!(preflight(&recipe("input-screen").unwrap()).is_ok());
    }
}
