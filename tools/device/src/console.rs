//! The JSON console: one request, sent once, matched to its own reply.
//!
//! A reboot, disconnect or timeout after a mutation leaves its outcome
//! uncertain; callers inspect state instead of replaying the command.

use std::collections::BTreeMap;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::Result;
use crate::usb::Tty;

/// Longer than the console's 256-byte line, so the line it ends is rejected
/// as overlong, together with any partial line the device already held.
const RESYNC: &[u8] = &[b'#'; 257];
const RESYNC_REJECTION: &str = "line exceeds 256 bytes";
const MAX_LINE: usize = 4096;
pub const REPLY_SECONDS: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub id: i64,
    pub status: String,
    pub data: String,
}

impl Reply {
    pub fn json(&self) -> String {
        serde_json::json!({"type": "reply", "id": self.id, "status": self.status, "data": self.data})
            .to_string()
    }

    pub fn fields(&self) -> BTreeMap<String, String> {
        fields(&self.data)
    }
}

/// The `key=value` tokens of a reply's data; values may be empty.
pub fn fields(text: &str) -> BTreeMap<String, String> {
    text.split_whitespace()
        .filter_map(|token| token.split_once('='))
        .filter(|(key, _)| !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

pub fn random_u32() -> u32 {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    hasher.finish() as u32
}

pub struct Console {
    tty: Tty,
    log: File,
    request_id: i64,
    pending: Vec<u8>,
    boot: Option<i64>,
    resync: bool,
}

impl Console {
    /// Open without a reset. The caller holds the device lock.
    pub fn open(port: &str, log: &Path) -> Result<Console> {
        let tty = Tty::open(port).map_err(|error| format!("{port}: {error}"))?;
        let log = File::options()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|error| format!("{}: {error}", log.display()))?;
        Ok(Console {
            tty,
            log,
            // A late reply to an earlier process never matches this one's ids.
            request_id: i64::from(random_u32() & 0x3FFF_FFFF) + 1,
            pending: Vec::new(),
            boot: None,
            resync: true,
        })
    }

    pub fn next_id(&self) -> i64 {
        self.request_id + 1
    }

    /// Send once and wait for its reply. The caller decides what an uncertain mutation means.
    pub fn command(&mut self, command: &str, timeout: Duration) -> Result<Reply> {
        check_command(command, self.next_id())?;
        self.request_id += 1;
        let mut request = Vec::new();
        // A fresh attachment can hold output nobody read and the device a
        // partial line nobody here wrote: lead the first request with RESYNC;
        // everything up to its rejection predates it.
        let mut resync = self.resync;
        if resync {
            request.extend_from_slice(RESYNC);
            request.push(b'\n');
        }
        request.extend_from_slice(format!("CMD {} {command}\n", self.request_id).as_bytes());
        let deadline = Instant::now() + timeout;
        let written = loop {
            match self.tty.write(&request) {
                Ok(Some(written)) => break written,
                Ok(None) => {}
                Err(error) => {
                    return Err(format!(
                        "USB write failed ({error}); {command} was not submitted"
                    ));
                }
            }
            // A re-enumerated tty may exist before it accepts output.
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(format!(
                    "USB not writable for {} s; {command} was not submitted",
                    timeout.as_secs()
                ));
            };
            let _ = self.tty.wait(true, left.min(Duration::from_millis(200)));
        };
        if written != request.len() {
            return Err(format!(
                "short USB write of {command}; its outcome is uncertain"
            ));
        }
        self.resync = false;
        let mut buffer = [0u8; 65536];
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.tty.wait(false, left.min(Duration::from_millis(200))) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    return Err(format!(
                        "device disconnected ({error}); the outcome of {command} is uncertain"
                    ));
                }
            }
            let data = match self.tty.read(&mut buffer) {
                Ok(Some(read)) => &buffer[..read],
                Ok(None) => continue,
                Err(error) => {
                    return Err(format!(
                        "device disconnected ({error}); the outcome of {command} is uncertain"
                    ));
                }
            };
            let _ = self.log.write_all(data);
            let mut data = data;
            if resync {
                resync = !skip_to_resync(&mut self.pending, data);
                if resync {
                    continue;
                }
                data = &[];
            }
            if let Some(reply) =
                terminal_reply(&mut self.pending, data, self.request_id, &mut self.boot)
                    .map_err(|error| format!("{error}; the outcome of {command} is uncertain"))?
            {
                return Ok(reply);
            }
        }
        Err(format!(
            "no reply to {command} within {} s; its outcome is uncertain",
            timeout.as_secs()
        ))
    }
}

/// Commands fit one console line: ASCII, no line breaks, at most 256 bytes framed.
pub fn check_command(command: &str, id: i64) -> Result<()> {
    let framed = format!("CMD {id} {command}");
    if command.is_empty()
        || !framed.is_ascii()
        || framed.len() > 256
        || framed.bytes().any(|byte| matches!(byte, 0 | b'\n' | b'\r'))
    {
        return Err("commands are printable ASCII within the 256-byte console line".into());
    }
    Ok(())
}

/// Drop complete lines through the rejection of RESYNC; true once it has been seen.
pub fn skip_to_resync(pending: &mut Vec<u8>, data: &[u8]) -> bool {
    pending.extend_from_slice(data);
    while let Some(at) = pending.iter().position(|&byte| byte == b'\n') {
        let line: Vec<u8> = pending.drain(..=at).collect();
        if let Ok(reply) = serde_json::from_slice::<Value>(&line[..at])
            && reply["type"] == "reply"
            && reply["data"] == RESYNC_REJECTION
        {
            return true;
        }
    }
    false
}

/// The reply to `expected` once its line is complete.
pub fn terminal_reply(
    pending: &mut Vec<u8>,
    data: &[u8],
    expected: i64,
    boot: &mut Option<i64>,
) -> Result<Option<Reply>> {
    pending.extend_from_slice(data);
    while let Some(at) = pending.iter().position(|&byte| byte == b'\n') {
        let line: Vec<u8> = pending.drain(..=at).collect();
        let line = &line[..at];
        if line.len() > MAX_LINE {
            return Err("oversized USB terminal line".into());
        }
        if line.windows(13).any(|window| window == b"CYCLING_BOOT ") {
            return Err("device rebooted during the command".into());
        }
        let Ok(reply) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if reply["type"] == "log" {
            // The first integer boot token names this attachment's boot.
            if let Some(token) = reply["boot"].as_i64() {
                if boot.is_some_and(|seen| seen != token) {
                    return Err("device rebooted during the command".into());
                }
                *boot = Some(token);
            } else if reply["component"] == "boot" {
                return Err("boot record has no identity".into());
            }
            continue;
        }
        if reply["type"] != "reply" {
            continue;
        }
        // The firmware drops the id when a line does not parse; with one
        // command outstanding, its id-zero rejection belongs to that command.
        let id = reply["id"].as_i64();
        let parse_rejection =
            id == Some(0) && matches!(reply["status"].as_str(), Some("INVALID" | "OVERLONG"));
        if id != Some(expected) && !parse_rejection {
            continue;
        }
        let (Some(id), Some(status), Some(data)) =
            (id, reply["status"].as_str(), reply["data"].as_str())
        else {
            return Err("malformed terminal reply".into());
        };
        return Ok(Some(Reply {
            id,
            status: status.to_owned(),
            data: data.to_owned(),
        }));
    }
    if pending.len() > MAX_LINE {
        return Err("oversized USB terminal line".into());
    }
    Ok(None)
}

/// How long a restarted device gets to answer INFO, then to admit work.
pub const BOOT_SECONDS: Duration = Duration::from_secs(25);
pub const STARTUP_SECONDS: Duration = Duration::from_secs(30);

/// What `ready` saw: the INFO fields of the boot that answered.
pub struct Ready {
    pub info: BTreeMap<String, String>,
    pub waited: Duration,
}

/// Wait until the device answers INFO and admits work: read-only SETTINGS
/// stops answering `BUSY starting`. A device in charging standby (`BUSY power
/// transition`) is woken once with `POWER WAKE`. `resolve` names the port again
/// on each attempt, since a reset can renumber the tty.
pub fn ready(resolve: &dyn Fn() -> Result<String>, log: &Path) -> Result<Ready> {
    let started = Instant::now();
    let answer_by = started + BOOT_SECONDS;
    let mut last = String::from("no port yet");
    let (mut console, info) = loop {
        if Instant::now() >= answer_by {
            return Err(format!(
                "the device did not answer INFO within {} s ({last})",
                BOOT_SECONDS.as_secs()
            ));
        }
        let attempt = resolve().and_then(|port| {
            let mut console = Console::open(&port, log)?;
            let reply = console.command("INFO", Duration::from_secs(3))?;
            Ok((console, reply))
        });
        match attempt {
            Ok((console, reply)) if reply.status == "OK" => break (console, reply.fields()),
            Ok((_, reply)) => last = format!("INFO answered {} {}", reply.status, reply.data),
            Err(error) => last = error,
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    let admit_by = Instant::now() + STARTUP_SECONDS;
    let mut woken = false;
    loop {
        let reply = console.command("SETTINGS", REPLY_SECONDS)?;
        if reply.status != "BUSY" {
            return Ok(Ready {
                info,
                waited: started.elapsed(),
            });
        }
        if reply.data == "power transition" && !woken {
            let wake = console.command("POWER WAKE", REPLY_SECONDS)?;
            eprintln!(
                "charging standby: POWER WAKE answered {} {}",
                wake.status, wake.data
            );
            woken = true;
        }
        if Instant::now() >= admit_by {
            return Err(format!(
                "the device answers INFO but still refuses work after {} s: BUSY {}",
                STARTUP_SECONDS.as_secs(),
                reply.data
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(
        pending: &mut Vec<u8>,
        data: &str,
        id: i64,
        boot: &mut Option<i64>,
    ) -> Result<Option<Reply>> {
        terminal_reply(pending, data.as_bytes(), id, boot)
    }

    #[test]
    fn a_reply_completes_only_its_own_request() {
        let (mut pending, mut boot) = (Vec::new(), None);
        let other = r#"{"type":"reply","id":6,"status":"OK","data":"old"}"#;
        let mine = r#"{"type":"reply","id":7,"status":"OK","data":"slot=B"}"#;
        assert_eq!(
            reply(
                &mut pending,
                &format!("{other}\n{}", &mine[..10]),
                7,
                &mut boot
            ),
            Ok(None)
        );
        let got = reply(&mut pending, &format!("{}\n", &mine[10..]), 7, &mut boot)
            .unwrap()
            .unwrap();
        assert_eq!((got.id, got.status.as_str()), (7, "OK"));
        assert_eq!(got.fields()["slot"], "B");
    }

    #[test]
    fn a_parse_rejection_answers_the_one_outstanding_request() {
        let (mut pending, mut boot) = (Vec::new(), None);
        let line = "{\"type\":\"reply\",\"id\":0,\"status\":\"INVALID\",\"data\":\"\"}\n";
        assert_eq!(
            reply(&mut pending, line, 9, &mut boot)
                .unwrap()
                .unwrap()
                .status,
            "INVALID"
        );
        let success = "{\"type\":\"reply\",\"id\":0,\"status\":\"OK\",\"data\":\"\"}\n";
        assert_eq!(reply(&mut pending, success, 9, &mut boot), Ok(None));
    }

    #[test]
    fn a_reboot_during_the_command_makes_it_uncertain() {
        let (mut pending, mut boot) = (Vec::new(), None);
        let log = |boot: u32| format!("{{\"type\":\"log\",\"boot\":{boot},\"seq\":1}}\n");
        assert_eq!(reply(&mut pending, &log(4), 1, &mut boot), Ok(None));
        assert!(reply(&mut pending, &log(5), 1, &mut boot).is_err());
        let (mut pending, mut boot) = (Vec::new(), None);
        assert!(
            reply(
                &mut pending,
                "CYCLING_BOOT version=1 board=x\n",
                1,
                &mut boot
            )
            .is_err()
        );
    }

    #[test]
    fn output_before_the_resync_rejection_is_dropped() {
        let mut pending = Vec::new();
        let stale = "{\"type\":\"reply\",\"id\":3,\"status\":\"OK\",\"data\":\"stale\"}\n";
        assert!(!skip_to_resync(&mut pending, stale.as_bytes()));
        let rejection = format!(
            "{{\"type\":\"reply\",\"id\":0,\"status\":\"OVERLONG\",\"data\":\"{RESYNC_REJECTION}\"}}\nrest"
        );
        assert!(skip_to_resync(&mut pending, rejection.as_bytes()));
        assert_eq!(pending, b"rest");
    }

    #[test]
    fn commands_must_fit_one_console_line() {
        assert!(check_command("STATUS", 1).is_ok());
        assert!(check_command("A\nB", 1).is_err());
        assert!(check_command(&"X".repeat(251), 1).is_err());
        assert!(check_command(&"X".repeat(250), 1).is_ok());
        assert!(check_command("", 1).is_err());
    }
}
