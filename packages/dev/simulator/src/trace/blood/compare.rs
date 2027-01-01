use super::{Check, Coverage, translate};
use crate::trace::timeline::field;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use vana_domain::ride::log::Sample;

#[derive(Deserialize)]
struct Row {
    at_ms: u64,
    phase: String,
    active_ms: u64,
    odometer_mm: u64,
    speed_mm_s: Option<u32>,
    power_3s_w: Option<u16>,
    heart_bpm: Option<u16>,
    cadence_rpm: Option<u16>,
    gradient_tenths: Option<i16>,
}

#[derive(Serialize)]
struct Difference {
    count: usize,
    first_ms: u64,
    recorded: String,
    blood: String,
}

#[derive(Serialize)]
pub struct Comparison {
    pub coverage: Coverage,
    checks: usize,
    compared: BTreeMap<&'static str, usize>,
    differences: BTreeMap<&'static str, Difference>,
}

impl Comparison {
    pub fn matched(&self) -> bool {
        !self.compared.is_empty()
            && self.differences.is_empty()
            && self.coverage.oversized_records == 0
            && self.coverage.lost_blocks == 0
            && self.coverage.lost_bytes == 0
            && self.coverage.input_lost == 0
    }

    fn reading(&mut self, ms: u64, name: &'static str, recorded: &str, blood: &str) {
        *self.compared.entry(name).or_default() += 1;
        if recorded != blood {
            self.differences
                .entry(name)
                .or_insert_with(|| Difference {
                    count: 0,
                    first_ms: ms,
                    recorded: recorded.to_owned(),
                    blood: blood.to_owned(),
                })
                .count += 1;
        }
    }

    fn check(&mut self, check: &Check, row: Row) -> Result<(), String> {
        if row.at_ms != check.at_ms {
            return Err(format!(
                "expected SHOW at {} ms, got {} ms",
                check.at_ms, row.at_ms
            ));
        }
        if let Some(state) = check.ride.as_deref() {
            let actual = match row.phase.as_str() {
                "home" => "ready",
                "done" => "saved",
                "confirm" => "paused",
                value @ ("recording" | "paused" | "auto_paused") => value,
                _ => return Err(format!("unknown Blood phase at {} ms", check.at_ms)),
            };
            match state {
                "ready" | "saved" | "recording" | "paused" | "auto_paused" => {
                    self.reading(row.at_ms, "ride", state, actual)
                }
                _ => self.coverage.skip("media state"),
            }
        }
        if let Some(expected) = &check.shown {
            let sample = Sample {
                speed_mm_s: row.speed_mm_s,
                power_watts: row.power_3s_w,
                heart_bpm: row.heart_bpm,
                cadence_tenths: row.cadence_rpm.map(|v| v.saturating_mul(10)),
                gradient_tenths: row.gradient_tenths,
                ..Sample::new()
            };
            let mut shown = String::new();
            vana::screens::ride::shown(&mut shown, row.active_ms / 1000, &sample, row.odometer_mm)
                .map_err(|e| e.to_string())?;
            for key in vana::screens::ride::READINGS {
                if let Some(recorded) = field(expected, key) {
                    self.reading(row.at_ms, key, recorded, field(&shown, key).unwrap());
                }
            }
        }
        Ok(())
    }
}

impl fmt::Display for Comparison {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = &self.coverage;
        writeln!(
            out,
            "Blood replay over {} ms, {} passes, {} snapshots",
            c.duration_ms, c.passes, self.checks
        )?;
        writeln!(
            out,
            "Compared {:?} with a fresh profile and journal",
            self.compared
        )?;
        for (field, d) in &self.differences {
            writeln!(
                out,
                "{field} differed {} times, first at {} ms (recorded {}, Blood {})",
                d.count, d.first_ms, d.recorded, d.blood
            )?;
        }
        writeln!(out, "Replayed inputs {:?}", c.inputs)?;
        writeln!(out, "Outside the comparison {:?}", c.unsupported)?;
        writeln!(
            out,
            "Lost {} blocks, {} bytes, {} inputs, {} oversized records",
            c.lost_blocks, c.lost_bytes, c.input_lost, c.oversized_records
        )?;
        writeln!(
            out,
            "Compared readings matched without reported losses = {}",
            self.matched()
        )
    }
}

/// Keep recorded locations in the pipe. Read only the fields we compare
/// and never forward a failing simulator's input or diagnostic payload.
pub fn compare(bytes: &[u8], binary: OsString) -> Result<Comparison, String> {
    let replay = translate(bytes)?;
    if replay.script.len() > 64 * 1024 * 1024 {
        return Err("translated script exceeds the simulator's 64 MiB input limit".into());
    }
    let mut result = Comparison {
        coverage: replay.coverage,
        checks: replay.checks.len(),
        compared: BTreeMap::new(),
        differences: BTreeMap::new(),
    };
    let mut child = Command::new(binary)
        .arg("--passes")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start BLOOD_SIM: {e}"))?;
    let read = (|| -> Result<(), String> {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(replay.script.as_bytes())
            .map_err(|e| e.to_string())?;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        for check in &replay.checks {
            let line = lines
                .next()
                .ok_or_else(|| format!("no Blood snapshot at {} ms", check.at_ms))?
                .map_err(|e| e.to_string())?;
            let row = serde_json::from_str(&line)
                .map_err(|_| format!("invalid Blood snapshot at {} ms", check.at_ms))?;
            result.check(check, row)?;
        }
        if lines.next().is_some() {
            return Err("extra Blood snapshots".into());
        }
        Ok(())
    })();
    if read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    read?;
    if !status.success() {
        return Err(format!("Blood simulator failed ({status})"));
    }
    Ok(result)
}
