use serde_json::{json, Value as Json};
use std::collections::VecDeque;

pub const FILE: &str = "app:/data/vana-log.jsonl";
/// About 60 KB: a night of revision reminders and a few passes.
pub const LINES: usize = 500;
#[derive(Default)]
pub struct Log {
    lines: VecDeque<(f64, String)>,
    /// The lines an earlier launch kept are in `lines`.
    pub read: bool,
    /// Lines since the file was last written.
    pub unsaved: bool,
    /// The app called after a sleep of unknown length: the clock in hand is
    /// the last reply's, so the lines since take the next reading's time.
    asleep: bool,
    unclocked: usize,
}

impl Log {
    pub fn note(&mut self, at_ms: f64, what: impl Into<String>) {
        self.lines.push_back((at_ms, what.into()));
        while self.lines.len() > LINES {
            self.lines.pop_front();
        }
        self.unsaved = true;
        self.unclocked += usize::from(self.asleep);
    }

    /// The app called: how long since the last reply is unknown.
    pub fn called(&mut self) {
        self.asleep = true;
    }

    /// The Swift module read the clock: the lines that waited for it take its time.
    pub fn clock(&mut self, now_ms: f64) {
        let waited = std::mem::take(&mut self.unclocked).min(self.lines.len());
        for line in self.lines.iter_mut().rev().take(waited) {
            line.0 = now_ms;
        }
        self.asleep = false;
    }

    /// No call waits on a reply: the lines since keep the last reply's time,
    /// not one a later wake reads.
    pub fn settled(&mut self) {
        self.asleep = false;
        self.unclocked = 0;
    }

    /// The file's lines go before this launch's; a line that does not read is dropped.
    pub fn merge(&mut self, kept: &[u8]) {
        let earlier = String::from_utf8_lossy(kept)
            .lines()
            .filter_map(|l| serde_json::from_str::<Json>(l).ok())
            .filter_map(|v| Some((v["t"].as_f64()?, v["what"].as_str()?.to_string())))
            .collect::<Vec<_>>();
        for line in earlier.into_iter().rev() {
            self.lines.push_front(line);
        }
        while self.lines.len() > LINES {
            self.lines.pop_front();
        }
        self.read = true;
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.lines.iter().flat_map(|(t, what)| format!("{}\n", json!({ "t": t, "what": what })).into_bytes()).collect()
    }

    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        self.lines.iter().map(|(_, what)| what.clone()).collect()
    }
}
