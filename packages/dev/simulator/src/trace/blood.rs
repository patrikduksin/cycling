//! Recorded C606 observations for the Blood simulator. The script can contain
//! the rider's location. Only coverage contains no trace payload.
use super::world::{self, World};
use crate::twin::script::{Hex, Named, declared};
use device_api::gps::FixState;
use device_api::input::Input;
use device_api::observation::{Observation, observation};
use device_api::{positioning, sensors};
use firmware_services::trace::{self, Call, End, Event};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write;
use vana_domain::ride::gps_speed::{MAX_HDOP_TENTHS, MIN_SATELLITES};

#[derive(Default)]
pub struct Replay {
    pub script: String,
    /// One recorded reference per SHOW, in script order.
    pub checks: Vec<Check>,
    pub coverage: Coverage,
}

#[derive(Default, Debug, Serialize)]
pub struct Check {
    pub at_ms: u64,
    pub ride: Option<String>,
    /// Recorded main-page readings, for `trace::timeline::field`.
    pub shown: Option<String>,
    pub buttons: Vec<(u8, u16)>,
}

#[derive(Default, Debug, Serialize)]
pub struct Coverage {
    pub passes: usize,
    pub duration_ms: u64,
    pub inputs: BTreeMap<&'static str, usize>,
    /// Keys come only from the compiled method tables or fixed labels.
    pub unsupported: BTreeMap<String, usize>,
    pub lost_blocks: u64,
    pub lost_bytes: u64,
    /// Highest cumulative input queue loss reported by the companion.
    pub input_lost: u32,
    pub settings_replayed: bool,
}

/// Translate one power-on session. Uptime starts at zero, including any
/// time spent booting before the first recorded pass.
pub fn translate(bytes: &[u8]) -> Result<Replay, String> {
    let (header, mut events) = trace::decode(bytes).map_err(|e| e.to_string())?;
    if header.device != "c606" {
        return Err("expected a C606 trace".into());
    }
    let mut run = Run::default();
    for event in events.by_ref() {
        match event {
            Event::Pass { now_ms } => {
                run.begin(now_ms)?;
                run.replay.coverage.passes += 1;
            }
            Event::Call(call) => {
                // A block can resume midway through a pass whose start was lost.
                if call.now_ms != run.check.at_ms {
                    run.begin(call.now_ms)?;
                }
                run.call(call)?;
            }
            Event::NetworkTime(time) => {
                let utc = time
                    .unix_seconds
                    .and_then(|seconds| seconds.checked_mul(1000))
                    .and_then(|ms| ms.checked_add(time.millis.into()));
                if let Some(ms) = utc.filter(|_| time.millis < 1000) {
                    run.utc(ms);
                } else {
                    run.replay.coverage.skip("network time unavailable");
                }
            }
            Event::RideState(state) => {
                if run.check.ride.is_some() {
                    run.finish_pass(false)?;
                }
                match state {
                    "scanning" | "needs_init" | "foreign" | "formatting" | "clearing" | "ready"
                    | "recording" | "paused" | "auto_paused" | "saved" | "recovered" | "full"
                    | "error" | "unsupported" | "unavailable" | "corrupt" => {
                        run.check.ride = Some(state.into());
                    }
                    _ => run.replay.coverage.skip("unknown ride state"),
                }
            }
            Event::Shown(fields) => {
                if run.check.shown.is_some() {
                    run.finish_pass(false)?;
                }
                if fields.len() <= 96 && !fields.is_empty() && fields.split(' ').all(shown_field) {
                    run.check.shown = Some(fields.into());
                } else {
                    run.replay.coverage.skip("unknown displayed fields");
                }
            }
            Event::Lost { blocks, bytes } => {
                run.replay.coverage.lost_blocks += u64::from(blocks);
                run.replay.coverage.lost_bytes += u64::from(bytes);
            }
            Event::Repeated { method, count } => {
                let name = if declared(method).is_some() {
                    Named(method).to_string()
                } else {
                    "unknown method".into()
                };
                *run.replay.coverage.unsupported.entry(name).or_default() += usize::from(count);
            }
            Event::TooLarge { .. } => run.replay.coverage.skip("oversized record"),
            Event::Command(_) => run.replay.coverage.skip("command"),
            Event::Synthetic(_) => run.replay.coverage.skip("synthetic input"),
            Event::Forget(_) => run.replay.coverage.skip("external media change"),
            Event::PoweredOff => run.replay.coverage.skip("power off"),
            // Recorder bookkeeping, diagnostics and the rest of the seen layer.
            _ => {}
        }
    }
    if events.end() != Some(End::Complete) {
        return Err("torn or corrupt trace".into());
    }
    if run.replay.coverage.passes == 0 {
        return Err("trace contains no passes".into());
    }
    run.finish_pass(true)?;
    run.replay.coverage.duration_ms = run.check.at_ms;
    Ok(run.replay)
}

fn shown_field(field: &str) -> bool {
    let Some((name, value)) = field.split_once('=') else {
        return false;
    };
    matches!(
        name,
        "time" | "speed" | "power" | "hr" | "cad" | "dist" | "grade"
    ) && !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || b":.-+%".contains(&c))
}

#[derive(Default)]
struct Run {
    replay: Replay,
    check: Check,
    pending: Vec<(u64, &'static str, String)>,
    last_ms: u64,
    utc_anchor: Option<(u64, u64)>,
    battery: Option<(u64, (u8, u16))>,
    power: Option<(u64, u8)>,
    pressure: Option<(u64, sensors::Pressure)>,
    light: Option<(u64, sensors::Light)>,
    fix: Option<(u64, i32, i32, u32, bool, Option<u32>)>,
}

impl Coverage {
    fn skip(&mut self, what: impl Into<String>) {
        *self.unsupported.entry(what.into()).or_default() += 1;
    }

    // Snapshot reads can repeat one sensor's observation when another changes.
    fn fresh<T: Copy + Eq>(
        &mut self,
        last: &mut Option<(u64, T)>,
        sample: Observation<T>,
        name: &str,
    ) -> Option<(u64, T)> {
        let Observation::Fresh { value, received_ms } = sample else {
            self.skip(name);
            *last = None;
            return None;
        };
        let reading = (received_ms, value);
        (last.replace(reading) != Some(reading)).then_some(reading)
    }
}

impl Run {
    fn begin(&mut self, now_ms: u64) -> Result<(), String> {
        if now_ms < self.check.at_ms {
            return Err("trace pass clock went backwards".into());
        }
        self.finish_pass(false)?;
        self.check.at_ms = now_ms;
        Ok(())
    }

    fn input(&mut self, at: u64, verb: &'static str, args: impl Into<String>) {
        let at_ms = at.clamp(self.last_ms, self.check.at_ms);
        if at_ms != at {
            self.replay.coverage.skip("receipt outside replay window");
        }
        self.pending.push((at_ms, verb, args.into()));
    }

    fn finish_pass(&mut self, last: bool) -> Result<(), String> {
        let now = self.check.at_ms;
        // Calls read independent queues. Order by receipt within this pass,
        // keeping the order of the calls on ties. Never cross an earlier SHOW.
        self.pending.sort_by_key(|line| line.0);
        for (at_ms, verb, args) in self.pending.drain(..) {
            if at_ms - self.last_ms > 86_400_000 {
                return Err("Blood cannot advance over a day per event".into());
            }
            self.last_ms = at_ms;
            *self.replay.coverage.inputs.entry(verb).or_default() += 1;
            write!(self.replay.script, "{at_ms} {verb}").unwrap();
            if !args.is_empty() {
                write!(self.replay.script, " {args}").unwrap();
            }
            self.replay.script.push('\n');
        }
        if last
            || self.check.ride.is_some()
            || self.check.shown.is_some()
            || !self.check.buttons.is_empty()
        {
            if now - self.last_ms > 86_400_000 {
                return Err("Blood cannot advance over a day per event".into());
            }
            if now != self.last_ms {
                // SHOW alone reports the previous scheduled 10 ms tick.
                writeln!(self.replay.script, "{now} TICK").unwrap();
            }
            writeln!(self.replay.script, "{now} SHOW").unwrap();
            self.last_ms = now;
            self.replay.checks.push(std::mem::take(&mut self.check));
            self.check.at_ms = now;
        }
        Ok(())
    }

    fn utc(&mut self, ms: u64) {
        let now = self.check.at_ms;
        if self
            .utc_anchor
            .is_none_or(|(at, utc)| utc.checked_add(now - at) != Some(ms))
        {
            self.input(now, "UTC", ms.to_string());
            self.utc_anchor = Some((now, ms));
        }
    }

    fn call(&mut self, call: Call<'_>) -> Result<(), String> {
        let Some((capability, method)) = declared(call.method) else {
            self.replay.coverage.skip("unknown method");
            return Ok(());
        };
        let invalid = || format!("invalid {} observation", Named(call.method));
        match world::read(&call).ok_or_else(invalid)? {
            World::Edge(edge) => match edge.input {
                Input::Button { id, code } if id < 3 && (1..=32767).contains(&code) => {
                    self.input(edge.received_ms, "BUTTON", format!("{id} {code}"));
                    self.check.buttons.push((id, code));
                }
                Input::Touch(p) if p.x < 240 && p.y < 320 => {
                    self.input(edge.received_ms, "DOWN", format!("{} {}", p.x, p.y));
                }
                Input::Release => self.input(edge.received_ms, "UP", ""),
                Input::Cancel => self.input(edge.received_ms, "TOUCH", "LOSS"),
                _ => self.replay.coverage.skip("invalid C606 input"),
            },
            World::AntPacket(packet) => {
                let kind = packet.identity.device_type;
                // Blood accepts all eight-byte pages but ignores unknown profiles.
                let supported = match kind {
                    11 => packet.data[0] == 0x10,
                    120 => packet.data[0] & 0x7f != 0x52,
                    40 | 121..=123 => true,
                    _ => false,
                };
                if !supported {
                    self.replay.coverage.skip("unhandled ANT page");
                }
                if packet.loss_count > 0 {
                    self.replay.coverage.skip("ANT page with loss history");
                }
                self.input(
                    packet.received_ms,
                    "ANT_PAGE",
                    format!("{kind} {}", Hex(&packet.data)),
                );
            }
            World::Position(position) => self.position(position),
            World::Companion(Some(snapshot)) => {
                let coverage = &mut self.replay.coverage;
                coverage.input_lost = coverage.input_lost.max(snapshot.input_lost);
                self.battery(snapshot.battery);
                if let Some((at, value)) = self.replay.coverage.fresh(
                    &mut self.power,
                    snapshot.power,
                    "stale or unavailable power status",
                ) {
                    self.input(at, "POWER_STATUS", value.to_string());
                }
            }
            World::Other if (capability.name, method.name) == ("Power", "battery") => {
                let value: Option<(u8, u16, u64)> = call.decode().ok_or_else(invalid)?;
                let sample = value.map(|(pct, mv, at)| ((pct, mv), at));
                self.battery(observation(sample, call.now_ms, 5000));
            }
            World::Light(sample) => {
                if let Some((at, light)) = self.replay.coverage.fresh(
                    &mut self.light,
                    sample,
                    "stale or unavailable light",
                ) {
                    self.input(at, "AMBIENT", light.0.to_string());
                }
            }
            World::Physical(snapshot) => {
                if let Some((at, p)) = self.replay.coverage.fresh(
                    &mut self.pressure,
                    snapshot.pressure,
                    "stale or unavailable pressure",
                ) {
                    let pa = p.pressure_centi_pa;
                    let temp = p.temperature_centi_c;
                    if (1_000_000..=13_000_000).contains(&pa) && (-6000..=10000).contains(&temp) {
                        self.input(at, "PRESSURE", format!("{pa} {temp}"));
                    } else {
                        self.replay.coverage.skip("invalid pressure");
                    }
                }
                if snapshot.motion != [Observation::Unavailable; 2]
                    || snapshot.identity != Observation::Unavailable
                {
                    self.replay.coverage.skip("motion or identity");
                }
            }
            _ => self.replay.coverage.skip(Named(call.method).to_string()),
        }
        Ok(())
    }

    fn battery(&mut self, sample: Observation<(u8, u16)>) {
        if let Some((at, (pct, mv))) =
            self.replay
                .coverage
                .fresh(&mut self.battery, sample, "stale or unavailable battery")
        {
            if pct <= 100 && (2000..=5000).contains(&mv) {
                self.input(at, "BATTERY", format!("{pct} {mv}"));
            } else {
                self.replay.coverage.skip("invalid battery");
            }
        }
    }

    fn position(&mut self, position: Option<positioning::Snapshot>) {
        let now = self.check.at_ms;
        if let Some(utc) = position.and_then(|s| s.gps.utc_ms) {
            self.utc(utc);
        }
        let Some(snapshot) = position.filter(|s| s.gps.state == FixState::Fresh) else {
            if self.fix.take().is_some() {
                self.input(now, "GPS_LOST", "");
            } else {
                self.replay.coverage.skip("no GPS fix");
            }
            return;
        };
        let gps = snapshot.gps;
        let at = gps
            .age_ms
            .and_then(|age| now.checked_sub(age))
            .or(snapshot.received_at_ms);
        let lat = gps.latitude_e7.filter(|v| v.unsigned_abs() <= 900_000_000);
        let lon = gps
            .longitude_e7
            .filter(|v| v.unsigned_abs() <= 1_800_000_000);
        let epoch = gps.epoch_ms.filter(|&ms| ms < 86_401_000);
        let (Some(at), Some(lat), Some(lon), Some(epoch)) = (at, lat, lon, epoch) else {
            self.replay.coverage.skip("incomplete or invalid GPS fix");
            return;
        };
        let good = gps.hdop_tenths.is_none_or(|v| v <= MAX_HDOP_TENTHS)
            && gps.satellites.is_none_or(|v| v >= MIN_SATELLITES);
        let fix = (at, lat, lon, epoch, good, gps.speed_mm_s);
        if self.fix.replace(fix) != Some(fix) {
            let mut args = format!("{lat} {lon} {epoch} {}", u8::from(good));
            if let Some(speed) = gps.speed_mm_s {
                write!(args, " {speed}").unwrap();
            }
            self.input(at, "GPS_FIX", args);
        }
    }
}

#[cfg(test)]
mod tests;
