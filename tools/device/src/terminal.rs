//! One-shot and interactive console commands, the device clock, and FORMAT.

use std::io::BufRead as _;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::console::{self, Console, REPLY_SECONDS, Reply};
use crate::{Result, firmware};

/// Commands after which the device restarts: the terminal returns once the new boot admits work.
fn restarts(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    matches!(words.as_slice(), ["RESTART"] | ["TEST", "11" | "12"])
}

/// Read until the device drops off USB or prints a new boot, within `limit`.
fn await_restart(console: &mut Console, limit: Duration) -> Result<()> {
    let deadline = Instant::now() + limit;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        // Any command fails once the boot changes or the port goes away.
        if console
            .command("INFO", left.min(Duration::from_secs(1)))
            .is_err()
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(format!(
        "the device did not restart within {} s",
        limit.as_secs()
    ))
}

pub struct Exchange<'a> {
    pub resolve: &'a dyn Fn() -> Result<String>,
    pub log: &'a Path,
    pub timeout: Duration,
}

impl Exchange<'_> {
    fn one(&self, console: &mut Console, command: &str) -> Result<bool> {
        let reply = console.command(command, self.timeout)?;
        println!("{}", reply.json());
        Ok(matches!(reply.status.as_str(), "OK" | "ACCEPTED"))
    }

    /// One command, or with None an interactive session on stdin. A one-shot
    /// restart returns once the new boot admits work; in a session the next
    /// line goes at once, so piping `TEST 11` ahead of a command resets the
    /// device in the middle of it.
    pub fn run(&self, command: Option<String>) -> Result<bool> {
        let mut console = Console::open(&(self.resolve)()?, self.log)?;
        if let Some(command) = command {
            let ok = self.one(&mut console, &command)?;
            if ok && restarts(&command) {
                await_restart(&mut console, Duration::from_secs(10))?;
                drop(console);
                let ready = console::ready(self.resolve, self.log)?;
                eprintln!(
                    "restarted: commit={} slot={}; ready for work after {:.1} s",
                    ready.info.get("commit").map_or("?", String::as_str),
                    ready.info.get("slot").map_or("?", String::as_str),
                    ready.waited.as_secs_f64()
                );
            }
            return Ok(ok);
        }
        if !self.one(&mut console, "INFO")? {
            return Ok(false);
        }
        eprintln!("Enter a command, or quit. USB logs are read while awaiting replies.");
        let stdin = std::io::stdin();
        loop {
            eprint!("cycling> ");
            let mut line = String::new();
            if stdin
                .lock()
                .read_line(&mut line)
                .map_err(|error| error.to_string())?
                == 0
            {
                return Ok(true);
            }
            let command = line.trim();
            if matches!(command.to_lowercase().as_str(), "quit" | "exit") {
                return Ok(true);
            }
            if command.is_empty() {
                continue;
            }
            if let Err(error) = self.one(&mut console, command) {
                eprintln!("{error}");
                if !error.starts_with("commands are") {
                    console = Console::open(&(self.resolve)()?, self.log)?;
                }
            }
        }
    }
}

pub fn time_sync(port: &str, log: &Path) -> Result<()> {
    let time = firmware::set_clock(port, log)?;
    println!("{}", serde_json::json!({"status": "OK", "data": time}));
    Ok(())
}

fn stores(reply: &Reply) -> Result<std::collections::BTreeMap<String, String>> {
    if reply.status != "OK" {
        return Err(format!("FORMAT: {} {}", reply.status, reply.data));
    }
    Ok(reply.fields())
}

/// What each store holds, or with `confirm` the wipe of all of them, which
/// restarts the device: this returns once the new boot reports every store formatted.
pub fn format(resolve: &dyn Fn() -> Result<String>, log: &Path, confirm: bool) -> Result<()> {
    let mut console = Console::open(&resolve()?, log)?;
    if !confirm {
        let held = stores(&console.command("FORMAT", REPLY_SECONDS)?)?;
        println!("{}", serde_json::to_string_pretty(&held).unwrap());
        return Ok(());
    }
    let reply = console.command("FORMAT CONFIRM", REPLY_SECONDS)?;
    if reply.status != "ACCEPTED" {
        return Err(format!("FORMAT CONFIRM: {} {}", reply.status, reply.data));
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut last = String::from("nothing yet");
    loop {
        if Instant::now() >= deadline {
            return Err(format!("FORMAT: gave up after 120 s: {last}"));
        }
        let polled = console.command("FORMAT", REPLY_SECONDS);
        match polled {
            Ok(reply) if reply.status == "BUSY" => {
                // The reset ends in charging standby on USB, which answers BUSY until woken.
                let companion = console.command("COMPANION", REPLY_SECONDS)?;
                if companion.fields().get("startup").map(String::as_str) == Some("charging") {
                    console.command("POWER WAKE", REPLY_SECONDS)?;
                }
                last = format!("BUSY {}", reply.data);
            }
            Ok(reply) => {
                let held = stores(&reply)?;
                let state = held.get("state").cloned().unwrap_or_default();
                if state == "failed" {
                    return Err(
                        "the wipe failed; power the device off and on, then format again".into(),
                    );
                }
                if !matches!(state.as_str(), "running" | "done")
                    && !held.values().any(|value| value == "unread")
                {
                    let left: Vec<&String> = held
                        .iter()
                        .filter(|(_, value)| *value == "foreign")
                        .map(|(name, _)| name)
                        .collect();
                    if !left.is_empty() {
                        return Err(format!("still not formatted after the restart: {left:?}"));
                    }
                    println!("{}", serde_json::to_string_pretty(&held).unwrap());
                    return Ok(());
                }
                last = format!("{held:?}");
            }
            Err(error) => {
                // The wipe restarts the device: open a new session on the new boot.
                last = error;
                console = console::ready(resolve, log)
                    .and_then(|_| Console::open(&resolve()?, log))
                    .map_err(|error| format!("FORMAT: the device did not come back: {error}"))?;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
