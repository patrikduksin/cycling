//! The phone's own record of what the link and the sync did, for a reader who
//! was not there: kept in `app:/data`, newest last, and sent to the cloud
//! after a pass that asked the device something, at most every few minutes.
use serde_json::{json, Value as Json};
use std::collections::VecDeque;

pub const FILE: &str = "app:/data/vana-log.jsonl";
/// About 60 KB: a night of revision reminders and a few passes.
pub const LINES: usize = 500;
/// The least time between two uploads, but after a pass that failed.
pub const SHIP_EVERY_MS: f64 = 5.0 * 60.0 * 1000.0;
/// A wake's note sends the log only once this many lines wait.
pub const SHIP_GROWTH: usize = 20;

/// What asks to send the log.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ship {
    /// A pass ended with a problem: send what is new now.
    Problem,
    /// A pass asked the device something.
    Pass,
    /// A wake: send only once the log has grown.
    Note,
}

#[derive(Default)]
pub struct Log {
    lines: VecDeque<(f64, String)>,
    /// The lines an earlier launch kept are in `lines`.
    pub read: bool,
    /// Lines since the file was last written.
    pub unsaved: bool,
    /// When the log was last sent, and the lines noted since.
    shipped_ms: Option<f64>,
    unshipped: usize,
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
        self.unshipped += 1;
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

    /// Whether `ship` sends the log at `now_ms`. A clock that moved back
    /// does not hold it.
    pub fn ship_due(&self, now_ms: f64, ship: Ship) -> bool {
        let rested = self.shipped_ms.is_none_or(|t| now_ms - t >= SHIP_EVERY_MS || now_ms < t);
        match ship {
            Ship::Problem => self.unshipped > 0,
            Ship::Pass => self.unshipped > 0 && rested,
            Ship::Note => self.unshipped >= SHIP_GROWTH && rested,
        }
    }

    pub fn shipped(&mut self, now_ms: f64) {
        self.shipped_ms = Some(now_ms);
        self.unshipped = 0;
    }

    /// The file's lines go before this launch's; a line that does not read is dropped.
    pub fn merge(&mut self, kept: &[u8]) {
        let earlier = String::from_utf8_lossy(kept)
            .lines()
            .filter_map(|l| serde_json::from_str::<Json>(l).ok())
            .filter_map(|v| Some((v["t"].as_f64()?, v["what"].as_str()?.to_string())))
            .collect::<Vec<_>>();
        self.unshipped += earlier.len();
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
