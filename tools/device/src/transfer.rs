//! The host side of the firmware's binary volume transfer session
//! (`packages/console/src/transfer.rs` owns the layout). `VOLUME TRANSFER` on
//! the line console hands the transport to it until `END`; each request gets
//! exactly one CRC-checked reply.

use std::time::{Duration, Instant};

use crate::Result;

pub const HEADER: usize = 36;
pub const MAX_PAYLOAD: usize = 4096;
const VERSION: u32 = 2;
const REQUEST: &[u8; 4] = b"C6VQ";
const REPLY: &[u8; 4] = b"C6VP";
/// One request's reply deadline. The device ends an idle session after 30 s.
pub const REPLY_SECONDS: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Hello = 1,
    End = 2,
    Volumes = 3,
    TerrainStatus = 10,
    TerrainBegin = 11,
    TerrainResume = 12,
    TerrainWrite = 13,
    TerrainVerify = 14,
    TerrainCommit = 15,
    TerrainCrc = 16,
    FilesStatus = 20,
    FilesFormat = 21,
    FilesList = 22,
    FilesBegin = 23,
    FilesWrite = 24,
    FilesCommit = 25,
    FilesRead = 26,
    FilesDelete = 27,
    FilesStat = 28,
    StoreStatus = 30,
    StoreList = 31,
    StoreRead = 32,
    StoreDelete = 33,
}

const STATUS: [&str; 15] = [
    "ok",
    "invalid",
    "media",
    "state",
    "range",
    "mismatch",
    "stale",
    "full",
    "not_found",
    "foreign",
    "uninitialized",
    "too_large",
    "corrupt",
    "empty",
    "hole",
];

/// A reply status by its protocol name; unknown codes keep their number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status(u16);

impl Status {
    pub const OK: Status = Status(0);
    pub const MEDIA: Status = Status(2);
    pub const FOREIGN: Status = Status(9);
    pub const UNINITIALIZED: Status = Status(10);
    pub const CORRUPT: Status = Status(12);
    pub const HOLE: Status = Status(14);

    pub fn name(self) -> String {
        STATUS
            .get(usize::from(self.0))
            .map_or_else(|| self.0.to_string(), |name| (*name).to_owned())
    }
}

#[derive(Debug)]
pub struct Answer {
    pub status: Status,
    pub arg: u64,
    pub count: u32,
    pub data: Vec<u8>,
}

/// The bytes a session runs over: the USB tty, or the device's own session in tests.
pub trait Link {
    fn send(&mut self, data: &[u8], deadline: Instant) -> Result<()>;
    /// Append whatever arrives before `deadline`; Ok(false) when nothing did.
    fn receive(&mut self, into: &mut Vec<u8>, deadline: Instant) -> Result<bool>;
}

pub struct Session<L: Link> {
    link: L,
    id: u32,
    pending: Vec<u8>,
    pub sectors: u64,
}

fn crc(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}

pub fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

pub fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

pub fn encode(op: Op, id: u32, arg: u64, count: u32, payload: &[u8]) -> Vec<u8> {
    let mut head = Vec::with_capacity(HEADER + payload.len());
    head.extend_from_slice(REQUEST);
    head.extend_from_slice(&(op as u16).to_le_bytes());
    head.extend_from_slice(&0u16.to_le_bytes());
    head.extend_from_slice(&id.to_le_bytes());
    head.extend_from_slice(&arg.to_le_bytes());
    head.extend_from_slice(&count.to_le_bytes());
    head.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    head.extend_from_slice(&crc(payload).to_le_bytes());
    let checksum = crc(&head);
    head.extend_from_slice(&checksum.to_le_bytes());
    head.extend_from_slice(payload);
    head
}

impl<L: Link> Session<L> {
    /// The session after `VOLUME TRANSFER` was accepted: says hello and checks the version.
    pub fn start(link: L) -> Result<Session<L>> {
        let mut session = Session {
            link,
            id: 0,
            pending: Vec::new(),
            sectors: 0,
        };
        let hello = session.call(Op::Hello, 0, 0, &[], &[])?.data;
        if hello.len() < 16 {
            return Err("short transfer HELLO reply".into());
        }
        let (version, max_payload) = (u32_at(&hello, 12), u32_at(&hello, 8));
        if version != VERSION || (max_payload as usize) < MAX_PAYLOAD {
            return Err(format!(
                "unsupported transfer session version={version} max_payload={max_payload}"
            ));
        }
        session.sectors = u64_at(&hello, 0);
        Ok(session)
    }

    /// Send one request and return its reply; a status other than ok or one of `allow` is an error.
    pub fn call(
        &mut self,
        op: Op,
        arg: u64,
        count: u32,
        payload: &[u8],
        allow: &[Status],
    ) -> Result<Answer> {
        if payload.len() > MAX_PAYLOAD {
            return Err(format!("{op:?} payload exceeds {MAX_PAYLOAD} bytes"));
        }
        self.id += 1;
        let deadline = Instant::now() + REPLY_SECONDS;
        self.link
            .send(&encode(op, self.id, arg, count, payload), deadline)?;
        loop {
            let Some(start) = self.pending.windows(4).position(|w| w == REPLY) else {
                // Keep a possible partial magic.
                let keep = self.pending.len().min(3);
                self.pending.drain(..self.pending.len() - keep);
                self.fill(self.pending.len() + 1, op, deadline)?;
                continue;
            };
            self.pending.drain(..start);
            self.fill(HEADER, op, deadline)?;
            if u32_at(&self.pending, 32) != crc(&self.pending[..32]) {
                self.pending.remove(0);
                continue;
            }
            let head = &self.pending[..HEADER];
            let (status, reply_op, id) = (u16_at(head, 4), u16_at(head, 6), u32_at(head, 8));
            let (reply_arg, reply_count) = (u64_at(head, 12), u32_at(head, 20));
            let (length, data_crc) = (u32_at(head, 24) as usize, u32_at(head, 28));
            if length > MAX_PAYLOAD {
                self.pending.remove(0);
                continue;
            }
            self.fill(HEADER + length, op, deadline)?;
            let data: Vec<u8> = self.pending.drain(..HEADER + length).skip(HEADER).collect();
            if id != self.id || reply_op != op as u16 {
                continue;
            }
            if crc(&data) != data_crc {
                return Err(format!("{op:?} reply payload corrupted in transit"));
            }
            let status = Status(status);
            if status != Status::OK && !allow.contains(&status) {
                return Err(format!("{op:?} failed: {}", status.name()));
            }
            return Ok(Answer {
                status,
                arg: reply_arg,
                count: reply_count,
                data,
            });
        }
    }

    fn fill(&mut self, size: usize, op: Op, deadline: Instant) -> Result<()> {
        while self.pending.len() < size {
            if Instant::now() >= deadline {
                return Err(format!(
                    "no {op:?} reply within {} s; its outcome is uncertain",
                    REPLY_SECONDS.as_secs()
                ));
            }
            self.link.receive(&mut self.pending, deadline)?;
        }
        Ok(())
    }

    /// End the session; where its time went on the device, as END reports it.
    pub fn end(mut self) -> Result<serde_json::Value> {
        let data = self.call(Op::End, 0, 0, &[], &[])?.data;
        if data.len() < 20 {
            return Ok(serde_json::json!({}));
        }
        let ms = |at| (f64::from(u32_at(&data, at)) / 100.0).round() / 10.0;
        Ok(serde_json::json!({
            "before_ms": ms(0),
            "serving_ms": ms(4),
            "sending_ms": ms(8),
            "waiting_ms": ms(12),
            "requests": u32_at(&data, 16),
        }))
    }
}

/// Run `work` in one session and end it however `work` ends.
pub fn with<L: Link, T>(
    link: L,
    work: impl FnOnce(&mut Session<L>) -> Result<T>,
) -> Result<(T, serde_json::Value)> {
    let mut session = Session::start(link)?;
    let done = work(&mut session);
    let ended = session.end();
    let done = done?;
    Ok((done, ended?))
}

#[cfg(test)]
mod tests;
