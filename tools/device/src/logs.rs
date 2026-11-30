//! Private, reconnecting JSON Lines capture, bounded by time and optionally
//! ended by the first line that matches a pattern.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Value, json};

use crate::usb::Tty;
use crate::{Result, nanos};

const MAX_LINE: usize = 4096;

pub struct Decoder<'a> {
    emit: Box<dyn FnMut(Value) + 'a>,
    pending: Vec<u8>,
    discard: bool,
    boot: Option<u64>,
    seq: Option<u64>,
    pub counts: BTreeMap<String, u64>,
    until: Option<Regex>,
    pub matched: Option<String>,
}

impl<'a> Decoder<'a> {
    pub fn new(emit: impl FnMut(Value) + 'a, until: Option<Regex>) -> Decoder<'a> {
        Decoder {
            emit: Box::new(emit),
            pending: Vec::new(),
            discard: false,
            boot: None,
            seq: None,
            counts: BTreeMap::new(),
            until,
            matched: None,
        }
    }

    pub fn host(&mut self, event: &str, fields: Value) {
        *self.counts.entry(event.to_owned()).or_default() += 1;
        let mut record = json!({"type": "host", "event": event, "host_ns": nanos()});
        if let (Some(record), Value::Object(fields)) = (record.as_object_mut(), fields) {
            record.extend(fields);
        }
        (self.emit)(record);
    }

    pub fn boundary(&mut self, event: &str, fields: Value) {
        if !self.pending.is_empty() || self.discard {
            self.host("truncated", json!({"bytes": self.pending.len()}));
        }
        self.pending.clear();
        self.discard = false;
        self.host(event, fields);
    }

    pub fn feed(&mut self, data: &[u8]) {
        for &byte in data {
            if byte == b'\n' {
                if !self.discard {
                    let line = std::mem::take(&mut self.pending);
                    self.line(&line);
                }
                self.pending.clear();
                self.discard = false;
            } else if !self.discard {
                if self.pending.len() == MAX_LINE {
                    self.host("overlong", json!({"limit": MAX_LINE}));
                    self.pending.clear();
                    self.discard = true;
                } else {
                    self.pending.push(byte);
                }
            }
        }
    }

    fn line(&mut self, raw: &[u8]) {
        if raw.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        if self.matched.is_none()
            && let Some(until) = &self.until
        {
            let text = String::from_utf8_lossy(raw);
            if until.is_match(&text) {
                self.matched = Some(text.into_owned());
            }
        }
        let Ok(mut record) = serde_json::from_slice::<Value>(raw) else {
            // Panic, ROM and legacy text stay in raw.bin.
            self.host("unstructured", json!({"bytes": raw.len()}));
            return;
        };
        match record["type"].as_str() {
            Some("log") => {
                let (Some(boot), Some(seq)) = (record["boot"].as_u64(), record["seq"].as_u64())
                else {
                    self.host("malformed_log", json!({}));
                    return;
                };
                if boot > u64::from(u32::MAX) || seq > u64::from(u32::MAX) {
                    self.host("malformed_log", json!({}));
                    return;
                }
                if Some(boot) != self.boot {
                    self.host(
                        "boot_boundary",
                        json!({"boot": boot, "initial": self.boot.is_none()}),
                    );
                    self.boot = Some(boot);
                    self.seq = None;
                }
                if let Some(previous) = self.seq
                    && seq != (previous + 1) & 0xFFFF_FFFF
                {
                    let missing = seq.wrapping_sub(previous + 1) & 0xFFFF_FFFF;
                    self.host(
                        "sequence_gap",
                        json!({"boot": boot, "previous": previous, "current": seq, "missing": missing}),
                    );
                }
                self.seq = Some(seq);
                *self.counts.entry("logs".into()).or_default() += 1;
                if matches!(record["level"].as_str(), Some("ERROR" | "WARN")) {
                    *self.counts.entry("errors_warnings".into()).or_default() += 1;
                }
            }
            Some("reply") => *self.counts.entry("replies".into()).or_default() += 1,
            _ => {
                self.host("unrecognized", json!({}));
                return;
            }
        }
        record["host_ns"] = json!(nanos());
        (self.emit)(record);
    }
}

fn private_file(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub struct Capture<'a> {
    pub port: &'a str,
    pub directory: &'a Path,
    pub seconds: Duration,
    pub commands: &'a [String],
    pub until: Option<Regex>,
}

/// Collect into `directory` until `seconds` pass or `until` matches a line.
/// Commands go once, on the first connection; a reconnect only asks INFO.
pub fn collect(capture: Capture) -> Result<Option<String>> {
    let directory = capture.directory;
    let mut raw = private_file(&directory.join("raw.bin"))?;
    let mut decoded = private_file(&directory.join("records.jsonl"))?;
    let mut failed = None;
    let mut decoder = Decoder::new(
        |record| {
            if let Err(error) = writeln!(decoded, "{record}") {
                failed.get_or_insert(error.to_string());
            }
        },
        capture.until,
    );
    decoder.host(
        "session_start",
        json!({"port": capture.port, "commands": capture.commands}),
    );
    let deadline = Instant::now() + capture.seconds;
    let mut tty: Option<Tty> = None;
    let mut retry = Duration::from_millis(100);
    let mut outgoing: Vec<u8> = Vec::new();
    let mut first = true;
    let mut buffer = [0u8; 16384];
    while Instant::now() < deadline && decoder.matched.is_none() {
        let Some(open) = &tty else {
            match Tty::open(capture.port) {
                Ok(opened) => {
                    tty = Some(opened);
                    decoder.boundary("connected", json!({}));
                    retry = Duration::from_millis(100);
                    outgoing = b"CMD 0 INFO\n".to_vec();
                    // Commands run once only: a reconnect never replays a mutation.
                    if first {
                        for (index, command) in capture.commands.iter().enumerate() {
                            outgoing.extend_from_slice(
                                format!("CMD {} {command}\n", index + 1).as_bytes(),
                            );
                        }
                        first = false;
                    }
                }
                Err(error) => {
                    decoder.host(
                        "open_retry",
                        json!({"errno": error.raw_os_error(), "delay": retry.as_secs_f64()}),
                    );
                    std::thread::sleep(retry);
                    retry = (retry * 2).min(Duration::from_secs(2));
                }
            }
            continue;
        };
        let step = (|| -> std::io::Result<Option<usize>> {
            if !outgoing.is_empty()
                && let Some(written) = open.write(&outgoing)?
            {
                outgoing.drain(..written);
            }
            if open.wait(false, Duration::from_millis(100))? {
                open.read(&mut buffer)
            } else {
                Ok(None)
            }
        })();
        match step {
            Ok(Some(read)) => {
                // Disk failures end the capture; they never pass as a serial retry.
                raw.write_all(&buffer[..read])
                    .map_err(|error| format!("raw.bin: {error}"))?;
                decoder.feed(&buffer[..read]);
            }
            Ok(None) => {}
            Err(error) => {
                decoder.boundary(
                    "disconnected",
                    json!({"error": error.to_string(), "unsent_bytes": outgoing.len()}),
                );
                outgoing.clear();
                tty = None;
            }
        }
    }
    decoder.boundary("session_end", json!({"matched": decoder.matched.is_some()}));
    let matched = decoder.matched.take();
    let counts = std::mem::take(&mut decoder.counts);
    drop(decoder);
    if let Some(error) = failed {
        return Err(format!("records.jsonl: {error}"));
    }
    let mut summary = private_file(&directory.join("summary.json"))?;
    writeln!(summary, "{:#}", json!(counts)).map_err(|error| format!("summary.json: {error}"))?;
    Ok(matched)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(input: &str, until: Option<&str>) -> (Vec<Value>, Option<String>) {
        let mut records = Vec::new();
        let mut decoder = Decoder::new(
            |record| records.push(record),
            until.map(|u| Regex::new(u).unwrap()),
        );
        decoder.feed(input.as_bytes());
        let matched = decoder.matched.take();
        drop(decoder);
        (records, matched)
    }

    fn events(records: &[Value]) -> Vec<&str> {
        records
            .iter()
            .filter_map(|record| record["event"].as_str())
            .collect()
    }

    #[test]
    fn a_skipped_sequence_number_is_reported_as_a_gap() {
        let input =
            "{\"type\":\"log\",\"boot\":7,\"seq\":1}\n{\"type\":\"log\",\"boot\":7,\"seq\":4}\n";
        let (records, _) = decode(input, None);
        assert_eq!(events(&records), ["boot_boundary", "sequence_gap"]);
        assert_eq!(records[2]["missing"], 2);
    }

    #[test]
    fn text_lines_are_kept_as_unstructured_and_can_end_the_capture() {
        let (records, matched) = decode(
            "Guru Meditation Error\n{\"type\":\"reply\",\"id\":0}\n",
            Some("Guru"),
        );
        assert_eq!(events(&records), ["unstructured"]);
        assert_eq!(matched.as_deref(), Some("Guru Meditation Error"));
    }

    #[test]
    fn an_overlong_line_is_dropped_whole() {
        let input = format!(
            "{}\n{{\"type\":\"reply\",\"id\":1}}\n",
            "x".repeat(MAX_LINE + 10)
        );
        let (records, _) = decode(&input, None);
        assert_eq!(events(&records), ["overlong"]);
        assert_eq!(records[1]["type"], "reply");
    }
}
