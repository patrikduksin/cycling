//! The firmware's diagnostic harness over the line console: a session that
//! injects synthetic input and captures the frames the shell hands to the
//! display driver. Screenshots, latency and scenario runs share it.
//!
//! Synthetic input does not verify physical sensing, and captured pixels are
//! what was submitted to the panel, not what the panel showed.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::Result;
use crate::console::{self, Console, Reply};
use crate::usb::Port;

pub type Fields = BTreeMap<String, String>;

/// The device's companion startup check and its sensor wait take up to about 55 s.
const READY_SECONDS: u64 = 90;
/// The device ends a harness session after this long without one of its operations.
const LEASE: Duration = Duration::from_secs(30);
pub const BUTTONS: [(&str, u8); 4] = [
    ("top-left", 0),
    ("bottom-left", 1),
    ("bottom-right", 2),
    ("center", 3),
];

pub fn button(value: &str) -> Result<u8> {
    BUTTONS
        .iter()
        .find(|(name, _)| *name == value)
        .map(|(_, id)| *id)
        .or_else(|| value.parse().ok().filter(|id| *id < 4))
        .ok_or(format!(
            "a button is top-left, bottom-left, bottom-right, center or 0..3, not {value}"
        ))
}

pub struct Harness<'a> {
    console: Console,
    resolve: &'a dyn Fn() -> Result<Port>,
    log: PathBuf,
    trace: File,
    pub session: Option<String>,
    pub boot: Option<String>,
    pub caps: Fields,
    last_lease: Instant,
    sequence: u32,
    pub requests: u32,
}

impl<'a> Harness<'a> {
    pub fn open(resolve: &'a dyn Fn() -> Result<Port>, evidence: &Path) -> Result<Harness<'a>> {
        let log = evidence.join("usb.log");
        let (console, _) = console::answer(resolve, &log)?;
        let trace_path = evidence.join("commands.jsonl");
        let trace =
            File::create(&trace_path).map_err(|e| format!("{}: {e}", trace_path.display()))?;
        let mut harness = Harness {
            console,
            resolve,
            log,
            trace,
            session: None,
            boot: None,
            caps: Fields::new(),
            last_lease: Instant::now(),
            sequence: 0,
            requests: 0,
        };
        harness.await_ready()?;
        Ok(harness)
    }

    /// Send once and trace the reply, whatever its status.
    pub fn request(&mut self, command: &str, timeout: Duration) -> Result<Reply> {
        if self.session.is_some()
            && !command.starts_with("HARNESS ")
            && self.last_lease.elapsed() > LEASE
        {
            self.operation("PING", &["OK"])?;
        }
        let started = Instant::now();
        self.requests += 1;
        let reply = self.console.command(command, timeout)?;
        let (command, data) = if command.starts_with("VANA ") {
            ("VANA [private]", "[private]")
        } else {
            (command, reply.data.as_str())
        };
        let line = json!({
            "host_s": started.elapsed().as_secs_f64(),
            "command": command,
            "reply": {"status": reply.status, "data": data},
        });
        let _ = writeln!(self.trace, "{line}");
        Ok(reply)
    }

    pub fn command(&mut self, command: &str, statuses: &[&str]) -> Result<Fields> {
        let reply = self.request(command, Duration::from_secs(30))?;
        if !statuses.contains(&reply.status.as_str()) {
            return Err(format!(
                "{command} returned {} {}",
                reply.status, reply.data
            ));
        }
        Ok(reply.fields())
    }

    /// Wait until the device admits work and return SETTINGS. Only the
    /// read-only SETTINGS probe repeats, so no mutation is ever replayed.
    pub fn await_ready(&mut self) -> Result<Fields> {
        let stop = Instant::now() + Duration::from_secs(READY_SECONDS);
        loop {
            let reply = self.request("SETTINGS", Duration::from_secs(30))?;
            match reply.status.as_str() {
                "OK" => return Ok(reply.fields()),
                "BUSY" => {}
                status => return Err(format!("SETTINGS returned {status} {}", reply.data)),
            }
            let words: Vec<&str> = reply.data.split_whitespace().collect();
            let stopped = words.iter().find_map(|word| match *word {
                "companion=charging" => {
                    Some("charging standby: `cargo dev terminal POWER WAKE` leaves it")
                }
                "companion=timed_out" | "companion=unavailable" | "companion=uncertain" => {
                    Some("startup failed: inspect `cargo dev terminal POWER` and COMPANION")
                }
                _ => None,
            });
            if let Some(why) = stopped {
                return Err(format!("the device is not ready ({}): {why}", reply.data));
            }
            if words.first() != Some(&"starting") {
                if reply.data == "power transition"
                    && self
                        .request("POWER", Duration::from_secs(8))?
                        .data
                        .contains("state: Charging")
                {
                    return Err("the device is in charging standby: `cargo dev terminal POWER WAKE` leaves it".into());
                }
                return Err(format!(
                    "SETTINGS returned BUSY {}; inspect `cargo dev terminal POWER`",
                    reply.data
                ));
            }
            if Instant::now() >= stop {
                return Err(format!(
                    "the device still starts after {READY_SECONDS} s ({}); inspect POWER and COMPANION",
                    reply.data
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub fn operation(&mut self, command: &str, statuses: &[&str]) -> Result<Fields> {
        let session = self.session.clone().ok_or("no harness session is open")?;
        let result = self.command(&format!("HARNESS {session} {command}"), statuses)?;
        self.last_lease = Instant::now();
        let expected = if command == "CLOSE" {
            "0"
        } else {
            session.as_str()
        };
        if result.get("boot") != self.boot.as_ref()
            || result.get("session").map(String::as_str) != Some(expected)
        {
            return Err(format!(
                "a stale session or boot answered {command}; its outcome is uncertain"
            ));
        }
        Ok(result)
    }

    pub fn open_session(&mut self) -> Result<()> {
        self.caps = self.command("HARNESS CAPS", &["OK"])?;
        let nonce = console::random_u32().to_string();
        let result = self.command(&format!("HARNESS OPEN {nonce} 120000"), &["OK"])?;
        if result.get("nonce") != Some(&nonce) || result.get("boot") != self.caps.get("boot") {
            return Err("the harness session open did not correlate".into());
        }
        self.session = result.get("session").cloned();
        self.boot = result.get("boot").cloned();
        Ok(())
    }

    pub fn close(&mut self) -> Result<()> {
        if self.session.is_some() {
            let closed = self.operation("CLOSE", &["OK"]);
            self.session = None;
            closed?;
        }
        Ok(())
    }

    /// Wait on the host, renewing the session's lease.
    pub fn delay(&mut self, seconds: f64) -> Result<()> {
        let mut left = seconds;
        while left > 0.0 {
            let span = left.min(LEASE.as_secs_f64() - 5.0);
            std::thread::sleep(Duration::from_secs_f64(span));
            left -= span;
            if self.session.is_some() {
                self.operation("PING", &["OK"])?;
            }
        }
        Ok(())
    }

    pub fn wait(
        &mut self,
        command: &str,
        condition: &[(&str, &str)],
        timeout: Duration,
        harness: bool,
    ) -> Result<Fields> {
        let stop = Instant::now() + timeout;
        loop {
            let result = if harness {
                self.operation(command, &["OK"])?
            } else {
                self.command(command, &["OK"])?
            };
            if condition
                .iter()
                .all(|(key, value)| result.get(*key).map(String::as_str) == Some(*value))
            {
                return Ok(result);
            }
            if Instant::now() >= stop {
                let want: Vec<String> = condition.iter().map(|(k, v)| format!("{k}={v}")).collect();
                return Err(format!(
                    "{command} did not reach {} within {:.0} s",
                    want.join(" "),
                    timeout.as_secs_f64()
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Run one input sequence; with `silent`, send nothing for that long after starting it.
    pub fn inject(&mut self, events: &[Event], silent: Duration) -> Result<Fields> {
        self.sequence += 1;
        let sequence = self.sequence;
        self.operation(&format!("INPUT BEGIN {sequence}"), &["OK"])?;
        for event in events {
            self.operation(
                &format!("INPUT ADD {sequence} {} {}", event.at_ms, event.event),
                &["ACCEPTED"],
            )?;
        }
        self.operation(&format!("INPUT RUN {sequence}"), &["ACCEPTED"])?;
        std::thread::sleep(silent);
        let result = self.wait(
            "INPUT STATUS",
            &[("state", "completed")],
            Duration::from_secs(35),
            true,
        )?;
        if result.get("accepted") != result.get("delivered")
            || result.get("losses").map(String::as_str) != Some("0")
            || result.get("held").map(String::as_str) != Some("false")
        {
            return Err("the input sequence lost events or left a held state".into());
        }
        Ok(result)
    }

    pub fn press(&mut self, button: u8) -> Result<Fields> {
        if !self
            .caps
            .get("buttons")
            .is_some_and(|ids| ids.split(',').any(|id| id == button.to_string()))
        {
            return Err(format!("button {button} is not advertised by this device"));
        }
        self.inject(
            &[Event {
                at_ms: 0,
                event: format!("BUTTON {button}"),
            }],
            Duration::ZERO,
        )
    }

    pub fn capture(
        &mut self,
        count: u32,
        interval_ms: u32,
        directory: &Path,
        name: &str,
        scale: u32,
    ) -> Result<Vec<Value>> {
        self.operation(
            &format!("CAPTURE START {count} {interval_ms}"),
            &["ACCEPTED"],
        )?;
        // A frame is captured when the owner next draws; static screens redraw at least every second.
        let wait = Duration::from_millis(u64::from(count * interval_ms)) + Duration::from_secs(10);
        let status = self.wait("CAPTURE STATUS", &[("state", "completed")], wait, true)?;
        let frames: Vec<u32> = status
            .get("frames")
            .map(|frames| {
                frames
                    .split(',')
                    .filter_map(|frame| frame.parse().ok())
                    .collect()
            })
            .unwrap_or_default();
        if frames.len() != count as usize {
            return Err(format!(
                "the capture completed {} of {count} frames",
                frames.len()
            ));
        }
        let mut results = Vec::new();
        for frame in frames {
            let meta = self.operation(&format!("CAPTURE META {frame}"), &["OK"])?;
            let field = |key: &str| meta.get(key).map(String::as_str).unwrap_or("");
            if field("complete") != "true"
                || field("submitted") != "true"
                || field("format") != "RGB565LE"
            {
                return Err(
                    "the captured frame is incomplete or its display submission failed".into(),
                );
            }
            let number = |key: &str| {
                field(key)
                    .parse::<u32>()
                    .map_err(|_| format!("CAPTURE META has no {key}"))
            };
            let (width, height, size) = (number("width")?, number("height")?, number("bytes")?);
            if size != width * height * 2 || size > 1 << 20 {
                return Err("invalid capture geometry or size".into());
            }
            let started = Instant::now();
            let before = self.requests;
            let data = self.read_frame(frame, size, field("crc32"))?;
            let path = directory.join(format!("{name}{frame}.png"));
            png_rgb565(&path, &data, width, height, scale)?;
            results.push(json!({
                "frame": frame,
                "path": path.display().to_string(),
                "width": width * scale,
                "height": height * scale,
                "crc32": field("crc32"),
                "render_ms": number("ended_ms")?.saturating_sub(number("started_ms")?),
                "transfer_s": (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
                "reads": self.requests - before,
            }));
        }
        Ok(results)
    }

    fn read_frame(&mut self, frame: u32, size: u32, crc: &str) -> Result<Vec<u8>> {
        let chunk_bytes: u32 = self
            .caps
            .get("chunk_bytes")
            .and_then(|bytes| bytes.parse().ok())
            .ok_or("HARNESS CAPS has no chunk_bytes")?;
        let mut data = Vec::with_capacity(size as usize);
        while (data.len() as u32) < size {
            let offset = data.len() as u32;
            let length = chunk_bytes.min(size - offset);
            let chunk =
                self.operation(&format!("CAPTURE READ {frame} {offset} {length}"), &["OK"])?;
            data.extend(decode_chunk(&chunk, frame, offset, length)?);
        }
        if format!("{:08x}", crc32fast::hash(&data)) != crc.to_lowercase() {
            return Err("the captured frame does not match its CRC".into());
        }
        Ok(data)
    }

    pub fn restart(&mut self) -> Result<Value> {
        let started = Instant::now();
        if self
            .command("INFO", &["OK"])?
            .get("recording")
            .map(String::as_str)
            != Some("false")
        {
            return Err("a restart needs a device that is not recording".into());
        }
        let previous = self.boot.clone();
        self.close()?;
        let reply = self.request("RESTART", Duration::from_secs(8))?;
        if !matches!(reply.status.as_str(), "OK" | "ACCEPTED") {
            return Err(format!("RESTART returned {} {}", reply.status, reply.data));
        }
        crate::terminal::await_restart(&mut self.console, Duration::from_secs(10))?;
        self.console = console::answer(self.resolve, &self.log)?.0;
        self.await_ready()?;
        let caps = self.command("HARNESS CAPS", &["OK"])?;
        self.boot = caps.get("boot").cloned();
        if caps.get("input").map(String::as_str) == Some("supported") {
            self.open_session()?;
        }
        if previous == self.boot {
            return Err("the boot identity did not change across RESTART".into());
        }
        Ok(json!({
            "elapsed_s": started.elapsed().as_secs_f64(),
            "boot": self.boot,
        }))
    }
}

pub struct Event {
    pub at_ms: u32,
    pub event: String,
}

fn decode_chunk(chunk: &Fields, frame: u32, offset: u32, requested: u32) -> Result<Vec<u8>> {
    let length: u32 = chunk
        .get("length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
    if chunk.get("frame") != Some(&frame.to_string())
        || chunk.get("offset") != Some(&offset.to_string())
        || length == 0
        || length > requested
    {
        return Err("a mixed or out-of-range capture chunk".into());
    }
    let encoded = chunk
        .get("hex")
        .and_then(|text| decode_hex(text))
        .filter(|encoded| encoded.len() <= 256)
        .ok_or("a malformed capture chunk")?;
    let payload = match chunk.get("encoding").map_or("raw", String::as_str) {
        "raw" => encoded,
        "rle565" => {
            if !encoded.len().is_multiple_of(4) {
                return Err("a truncated RLE tuple".into());
            }
            let mut payload = Vec::with_capacity(length as usize);
            for run in encoded.as_chunks::<4>().0 {
                let count = usize::from(u16::from_le_bytes([run[0], run[1]]));
                if count == 0 || payload.len() + count * 2 > length as usize {
                    return Err("an invalid RLE run length".into());
                }
                for _ in 0..count {
                    payload.extend_from_slice(&run[2..4]);
                }
            }
            payload
        }
        other => return Err(format!("unsupported capture encoding {other}")),
    };
    let crc = chunk
        .get("crc32")
        .and_then(|crc| u32::from_str_radix(crc, 16).ok());
    if payload.len() != length as usize || crc != Some(crc32fast::hash(&payload)) {
        return Err("a corrupt capture chunk".into());
    }
    Ok(payload)
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

pub fn png_rgb565(path: &Path, pixels: &[u8], width: u32, height: u32, scale: u32) -> Result<()> {
    if pixels.len() != (width * height * 2) as usize || !(1..=8).contains(&scale) {
        return Err("pixel bytes do not match the geometry".into());
    }
    let mut rgb = Vec::with_capacity((width * height * 3 * scale * scale) as usize);
    for y in 0..height {
        let mut row = Vec::with_capacity((width * 3 * scale) as usize);
        for x in 0..width {
            let at = ((y * width + x) * 2) as usize;
            let value = u32::from(u16::from_le_bytes([pixels[at], pixels[at + 1]]));
            let pixel = [
                ((value >> 11) * 255 / 31) as u8,
                (((value >> 5) & 63) * 255 / 63) as u8,
                ((value & 31) * 255 / 31) as u8,
            ];
            for _ in 0..scale {
                row.extend_from_slice(&pixel);
            }
        }
        for _ in 0..scale {
            rgb.extend_from_slice(&row);
        }
    }
    let file = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut encoder =
        png::Encoder::new(std::io::BufWriter::new(file), width * scale, height * scale);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&rgb))
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn screenshot(
    harness: &mut Harness,
    output: &Path,
    scale: u32,
    vana: &[String],
    presses: &[u8],
    settle: Duration,
) -> Result<Value> {
    let started = Instant::now();
    let caps = harness.command("HARNESS CAPS", &["OK"])?;
    if caps.get("capture").map(String::as_str) != Some("supported") {
        return Err(format!(
            "frame capture is {}: the firmware has no PSRAM for it",
            caps.get("capture").map_or("unsupported", String::as_str)
        ));
    }
    harness.open_session()?;
    let captured = (|| {
        if !vana.is_empty() || !presses.is_empty() {
            // A press while dimmed only wakes the screen.
            harness.command("ACTIVITY", &["OK"])?;
            for (index, command) in vana.iter().enumerate() {
                let reply = harness
                    .request(command, Duration::from_secs(30))
                    .map_err(|_| format!("--vana event {} has an uncertain outcome", index + 1))?;
                if reply.status != "OK" {
                    return Err(format!(
                        "--vana event {} returned {}",
                        index + 1,
                        reply.status
                    ));
                }
            }
            if vana.is_empty() || presses.is_empty() {
                std::thread::sleep(settle);
            }
        }
        for &button in presses {
            harness.press(button)?;
            std::thread::sleep(settle);
        }
        let directory = output.parent().unwrap_or(Path::new("."));
        let name = format!(
            ".{}-frame-",
            output.file_stem().unwrap_or_default().to_string_lossy()
        );
        harness.capture(1, 100, directory, &name, scale)
    })();
    let closed = harness.close();
    let mut frame = captured?.remove(0);
    closed?;
    let written = PathBuf::from(frame["path"].as_str().unwrap());
    std::fs::rename(&written, output).map_err(|e| format!("{}: {e}", output.display()))?;
    frame["path"] = json!(output.display().to_string());
    frame["status"] = json!("pass");
    frame["scale"] = json!(scale);
    frame["elapsed_s"] = json!((started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0);
    frame["physical_panel_verified"] = json!(false);
    Ok(frame)
}

/// VANA ignores presses within 350 ms of the previous one.
const PHASE_MS: std::ops::Range<u32> = 400..900;
/// Silence past a press's due time, for its pass and frame.
const DRAWN_MS: u32 = 250;

fn status_number(harness: &mut Harness, key: &str) -> Result<i64> {
    harness
        .command("STATUS", &["OK"])?
        .get(key)
        .and_then(|value| value.parse().ok())
        .ok_or(format!(
            "STATUS reports no {key}: the firmware does not time presses"
        ))
}

/// Time `count` synthetic presses of `button` to the end of their next frame,
/// and the idle frame rate over `idle`.
///
/// Each press is due at a random phase; terminal traffic keeps the console at
/// its busy pace, so nothing is sent from starting a press until it is due and
/// drawn. A physical input during the timed presses fails the run, since a
/// press it hides is timed to an unrelated frame.
pub fn latency(
    harness: &mut Harness,
    button: u8,
    count: u32,
    setup: &[u8],
    idle: Duration,
    seed: u64,
) -> Result<Value> {
    status_number(harness, "press_frames")?;
    status_number(harness, "display_ms")?;
    harness.open_session()?;
    let mut rng = seed;
    let mut phase = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        PHASE_MS.start + (rng % u64::from(PHASE_MS.end - PHASE_MS.start)) as u32
    };
    let measured = (|| -> Result<(Vec<i64>, Option<f64>, i64, i64)> {
        harness.command("ACTIVITY", &["OK"])?;
        std::thread::sleep(Duration::from_millis(500));
        for &step in setup {
            harness.press(step)?;
            std::thread::sleep(Duration::from_millis(500));
        }
        let before = harness.command("STATUS", &["OK"])?;
        harness.delay(idle.as_secs_f64())?;
        let after = harness.command("STATUS", &["OK"])?;
        let number = |fields: &Fields, key: &str| {
            fields
                .get(key)
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0)
        };
        let frames = number(&after, "display_submissions") - number(&before, "display_submissions");
        let elapsed = number(&after, "uptime_ms") - number(&before, "uptime_ms");
        let rate =
            (elapsed > 0).then(|| (frames as f64 * 100_000.0 / elapsed as f64).round() / 100.0);
        let frame_ms = number(&after, "display_ms");
        // Light a dimmed screen before anything is timed: a press on it only wakes it.
        let lit = status_number(harness, "display_submissions")?;
        harness.command("ACTIVITY", &["OK"])?;
        let stop = Instant::now() + Duration::from_secs(2);
        while status_number(harness, "display_submissions")? <= lit && Instant::now() < stop {
            std::thread::sleep(Duration::from_millis(50));
        }
        let touched = status_number(harness, "input_events")?;
        let mut samples = Vec::new();
        for _ in 0..count {
            harness.command("ACTIVITY", &["OK"])?;
            let before = status_number(harness, "press_frames")?;
            let at_ms = phase();
            harness.inject(
                &[Event {
                    at_ms,
                    event: format!("BUTTON {button}"),
                }],
                Duration::from_millis(u64::from(at_ms + DRAWN_MS)),
            )?;
            let stop = Instant::now() + Duration::from_secs(5);
            loop {
                let status = harness.command("STATUS", &["OK"])?;
                if number(&status, "press_frames") > before {
                    samples.push(number(&status, "press_frame_ms"));
                    break;
                }
                if Instant::now() >= stop {
                    return Err("no frame followed the press within 5 s".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let touched = status_number(harness, "input_events")? - touched;
        Ok((samples, rate, frame_ms, touched))
    })();
    let closed = harness.close();
    let (samples, rate, frame_ms, touched) = measured?;
    closed?;
    let mut ordered = samples.clone();
    ordered.sort_unstable();
    let median = if ordered.len() % 2 == 1 {
        ordered[ordered.len() / 2] as f64
    } else {
        (ordered[ordered.len() / 2 - 1] + ordered[ordered.len() / 2]) as f64 / 2.0
    };
    let mut verdict = json!({"status": "pass"});
    if touched != 0 {
        verdict = json!({"status": "fail", "error": "physical input during the timed presses; rerun with nobody touching the device"});
    }
    verdict["button"] = json!(button);
    verdict["presses"] = json!(count);
    verdict["press_frame_ms"] = json!(samples);
    verdict["median_ms"] = json!(median);
    verdict["p90_ms"] = json!(ordered[(ordered.len() * 9 / 10).min(ordered.len() - 1)]);
    verdict["max_ms"] = json!(ordered.last());
    verdict["idle_frames_per_s"] = json!(rate);
    verdict["idle_frame_ms"] = json!(frame_ms);
    verdict["physical_inputs"] = json!(touched);
    verdict["physical_panel_verified"] = json!(false);
    Ok(verdict)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> Fields {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn an_rle_chunk_expands_and_checks_its_crc() {
        let payload = [0x1f, 0x00, 0x1f, 0x00, 0x1f, 0x00];
        let crc = format!("{:08x}", crc32fast::hash(&payload));
        let chunk = fields(&[
            ("frame", "3"),
            ("offset", "0"),
            ("length", "6"),
            ("encoding", "rle565"),
            ("hex", "03001f00"),
            ("crc32", &crc),
        ]);
        assert_eq!(decode_chunk(&chunk, 3, 0, 64).unwrap(), payload);
        assert!(
            decode_chunk(&chunk, 4, 0, 64).is_err(),
            "another frame's chunk"
        );
        let mut corrupt = chunk.clone();
        corrupt.insert("hex".into(), "02001f00".into());
        assert!(decode_chunk(&corrupt, 3, 0, 64).is_err());
    }

    #[test]
    fn rgb565_becomes_full_range_rgb() {
        let path = std::env::temp_dir().join(format!("harness-{}.png", crate::nanos()));
        png_rgb565(&path, &[0x00, 0xf8, 0xe0, 0x07], 2, 1, 2).unwrap();
        let decoder = png::Decoder::new(std::io::BufReader::new(File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut rgb).unwrap();
        assert_eq!((reader.info().width, reader.info().height), (4, 2));
        assert_eq!(&rgb[..12], [255, 0, 0, 255, 0, 0, 0, 255, 0, 0, 255, 0]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn buttons_are_named_or_numbered() {
        assert_eq!(button("bottom-left"), Ok(1));
        assert_eq!(button("3"), Ok(3));
        assert!(button("4").is_err());
    }
}
