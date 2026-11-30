use crate::device::Civil;
use crate::pairing::{Bonding, Discovery, Mode, Pairing, SheetFailure};
use crate::shapes::Device;
use crate::sync::{Backoff, Fault, Manifest, RideEntry};
use serde_json::Value as Json;

#[derive(Default)]
pub struct Companion {
    pub pairing: Pairing,
    pub link: Link,
    pub sync: Sync,
    pub cloud: Option<Account>,
    /// A screen on show asks the device: its channel stays open between passes.
    pub held: bool,
}

pub struct Account(pub String);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unbond {
    Removed,
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Radio {
    Off,
    Unauthorized,
    Unsupported,
}

/// The Bluetooth link to the bike computer. `Connected` is the peripheral's
/// connection, held for as long as the two are near; a channel comes and
/// goes inside it, only for a pass or a screen that asks the device.
#[derive(Debug, Default)]
pub enum Link {
    NoBluetooth(Radio),
    #[default]
    Searching,
    Connected(Peer),
}

#[derive(Debug, Default)]
pub struct Peer {
    /// The device's sync revision, as read on connect or notified since.
    pub revision: Option<u32>,
    /// The revision this phone wrote back on this link.
    pub acked: Option<u32>,
    pub channel: Option<u32>,
    pub pass: Option<Running>,
    pub clocked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Running {
    pub step: Phase,
    pub done: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Rides,
    Workout,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Sync {
    Idle { last_ms: Option<f64> },
    Failed { at_ms: f64, why: Problem },
}

impl Default for Sync {
    fn default() -> Sync {
        Sync::Idle { last_ms: None }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Problem {
    Manifest(String),
    Storage(String),
    Account,
}

impl Problem {
    pub fn sentence(&self) -> String {
        match self {
            Problem::Manifest(why) => format!("This iPhone could not read its sync record ({why})."),
            Problem::Storage(why) => format!("This iPhone could not save a file ({why})."),
            Problem::Account => "The cloud refused this iPhone. Open the link from cycling.computer again.".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    PoweredOn,
    PoweredOff(Radio),
    Connected,
    /// Why, as the Swift module says it: iOS's error domain, code and words.
    Disconnected(String),
    Bonded,
    Unbonded(Unbond),
    Revision(u32),
    Opened(u32),
    Closed(u32),
    /// The sync service iOS found lacks these characteristics: a layout it
    /// cached from an older firmware.
    Missing(String),
    Mode(Mode),
    /// Whether iOS holds an accessory the sheet set up.
    Accessory(bool),
    /// The app came to the front, through the sheet.
    Foreground,
    SheetShown,
    SheetClosed,
    SheetFailed(SheetFailure),
}

impl Event {
    /// The event as the log says it.
    pub fn said(&self) -> String {
        match self {
            Event::PoweredOn => "bluetooth on".into(),
            Event::PoweredOff(radio) => format!("bluetooth {radio:?}").to_lowercase(),
            Event::Connected => "link connected".into(),
            Event::Disconnected(why) => format!("link lost: {why}"),
            Event::Bonded => "link encrypted".into(),
            Event::Unbonded(Unbond::Removed) => "the bike computer removed the bond".into(),
            Event::Unbonded(Unbond::Refused) => "pairing failed".into(),
            Event::Revision(n) => format!("revision {n}"),
            Event::Opened(channel) => format!("channel {channel} opened"),
            Event::Closed(channel) => format!("channel {channel} closed"),
            Event::Missing(what) => format!("the sync service on this iPhone lacks {what}: iOS kept an older layout"),
            Event::Mode(Mode::Scan) => "pairs by scanning".into(),
            Event::Mode(Mode::Sheet) => "pairs through the accessory sheet".into(),
            Event::Accessory(true) => "iOS holds the accessory".into(),
            Event::Accessory(false) => "iOS holds no accessory".into(),
            Event::Foreground => "in front".into(),
            Event::SheetShown => "the sheet shows".into(),
            Event::SheetClosed => "the sheet closed".into(),
            Event::SheetFailed(f) => format!("the sheet failed: {} {}", f.domain, f.code),
        }
    }

    pub fn parse(v: &Json) -> Option<Event> {
        if let Some(p) = v["powered"].as_str() {
            return Some(match p {
                "on" => Event::PoweredOn,
                "off" => Event::PoweredOff(Radio::Off),
                "unauthorized" => Event::PoweredOff(Radio::Unauthorized),
                _ => Event::PoweredOff(Radio::Unsupported),
            });
        }
        if v.get("connected").is_some() {
            return Some(Event::Connected);
        }
        if let Some(why) = v.get("disconnected") {
            return Some(Event::Disconnected(why.as_str().unwrap_or("no reason given").into()));
        }
        if v.get("bonded").is_some() {
            return Some(Event::Bonded);
        }
        if let Some(why) = v["unbonded"].as_str() {
            return Some(Event::Unbonded(if why == "removed" { Unbond::Removed } else { Unbond::Refused }));
        }
        if let Some(n) = v["revision"].as_u64() {
            return Some(Event::Revision(n as u32));
        }
        if v.get("opened").is_some() {
            return Some(Event::Opened(v["channel"].as_u64()? as u32));
        }
        if let Some(mode) = v["mode"].as_str() {
            return Some(Event::Mode(if mode == "sheet" { Mode::Sheet } else { Mode::Scan }));
        }
        if let Some(held) = v["accessory"].as_bool() {
            return Some(Event::Accessory(held));
        }
        if v.get("foreground").is_some() {
            return Some(Event::Foreground);
        }
        match v["sheet"].as_str() {
            Some("shown") => return Some(Event::SheetShown),
            Some("closed") => return Some(Event::SheetClosed),
            Some("failed") => {
                let domain = v["domain"].as_str().unwrap_or_default().into();
                return Some(Event::SheetFailed(SheetFailure { domain, code: v["code"].as_i64().unwrap_or_default() }));
            }
            _ => {}
        }
        if let Some(what) = v["missing"].as_str() {
            return Some(Event::Missing(what.into()));
        }
        v["closed"].as_u64().map(|n| Event::Closed(n as u32))
    }
}

impl Link {
    pub fn peer(&mut self) -> Option<&mut Peer> {
        match self {
            Link::Connected(p) => Some(p),
            _ => None,
        }
    }

    pub fn channel(&self) -> Option<u32> {
        match self {
            Link::Connected(p) => p.channel,
            _ => None,
        }
    }

    pub fn ready(&self) -> bool {
        self.channel().is_some()
    }

    pub fn on(&mut self, event: Event) {
        let old = std::mem::take(self);
        *self = match (old, event) {
            (_, Event::PoweredOff(radio)) => Link::NoBluetooth(radio),
            (Link::NoBluetooth(_), Event::PoweredOn) => Link::Searching,
            (link, Event::PoweredOn) => link,
            (Link::Connected(peer), Event::Connected) => Link::Connected(peer),
            (_, Event::Connected) => Link::Connected(Peer::default()),
            (Link::NoBluetooth(radio), Event::Disconnected(_)) => Link::NoBluetooth(radio),
            (_, Event::Disconnected(_)) => Link::Searching,
            (Link::Connected(mut peer), Event::Revision(n)) => {
                peer.revision = Some(n);
                Link::Connected(peer)
            }
            (Link::Connected(mut peer), Event::Opened(channel)) => {
                peer.channel = Some(channel);
                Link::Connected(peer)
            }
            (Link::Connected(mut peer), Event::Closed(channel)) => {
                if peer.channel == Some(channel) {
                    peer.channel = None;
                    peer.pass = None;
                }
                Link::Connected(peer)
            }
            (
                link,
                Event::Revision(_)
                | Event::Opened(_)
                | Event::Closed(_)
                | Event::Missing(_)
                | Event::Bonded
                | Event::Unbonded(_)
                | Event::Mode(_)
                | Event::Accessory(_)
                | Event::Foreground
                | Event::SheetShown
                | Event::SheetClosed
                | Event::SheetFailed(_),
            ) => link,
        };
    }

    pub fn forgotten(&mut self) {
        if !matches!(self, Link::NoBluetooth(_)) {
            *self = Link::Searching;
        }
    }

    /// The channel broke; the link stays.
    pub fn channel_lost(&mut self) {
        if let Link::Connected(peer) = self {
            peer.channel = None;
            peer.pass = None;
        }
    }

    pub fn progress(&mut self, change: impl FnOnce(&mut Running)) {
        if let Link::Connected(Peer { pass: Some(running), .. }) = self {
            change(running);
        }
    }
}

pub fn view(c: &Companion, manifest: &Manifest, now_ms: f64, utc_offset_min: i64) -> Device {
    let paired = c.pairing.paired();
    let (status, ink) = match (&c.link, c.pairing.bond) {
        (_, Bonding::Confirming) => ("Pairing", "vana.amber"),
        (Link::NoBluetooth(_), Bonding::Bonded) => ("Bluetooth Off", "vana.red"),
        (Link::Searching, Bonding::Bonded) => ("Not Connected", "-exact-secondary-label"),
        (Link::Connected(_), Bonding::Bonded) => ("Connected", "vana.green"),
        _ => ("Not Paired", "-exact-secondary-label"),
    };
    let failure = |why: &Problem| (why.sentence(), true);
    let waiting = manifest.waiting_ride().or(manifest.refused_upload()).map(|b| (wait_line(b, now_ms, utc_offset_min), b.fault != Fault::Cut));
    let (line, failed) = match (&c.link, &c.sync) {
        (Link::NoBluetooth(Radio::Off), _) => ("Turn on Bluetooth".into(), false),
        (Link::NoBluetooth(Radio::Unauthorized), _) => ("Allow Bluetooth for VANA in Settings".into(), false),
        (Link::NoBluetooth(Radio::Unsupported), _) => ("Bluetooth needs the iPhone app".into(), false),
        _ if !paired => c.pairing.line(),
        (Link::Connected(Peer { pass: Some(r), .. }), _) => (syncing(r), false),
        (_, Sync::Failed { why, .. }) => failure(why),
        _ if manifest.token_refused() && c.cloud.is_some() => failure(&Problem::Account),
        (_, Sync::Idle { .. }) if waiting.is_some() => waiting.unwrap_or_default(),
        (_, Sync::Idle { last_ms: Some(ms) }) => (format!("Synced {}", when(*ms, now_ms, utc_offset_min)), false),
        (Link::Searching, Sync::Idle { last_ms: None }) => ("Looking for your bike computer".into(), false),
        (Link::Connected(_), Sync::Idle { last_ms: None }) => ("Not synced yet".into(), false),
    };
    Device {
        paired,
        again: c.pairing.again(),
        sheet: matches!(c.pairing.discovery, Discovery::Sheet { .. }),
        connected: matches!(c.link, Link::Connected(_)),
        ready: c.link.ready(),
        status: status.into(),
        ink: ink.into(),
        failed,
        line,
        rides: rides(manifest, c.cloud.is_some()),
        workout: workout(manifest, c.cloud.is_some()),
    }
}

/// What a ride or a file waiting out a backoff waits for, and when it is tried again.
fn wait_line(b: &Backoff, now_ms: f64, utc_offset_min: i64) -> String {
    let why = &b.why;
    let sentence = match b.fault {
        Fault::Storage => format!("This iPhone could not save a ride ({why})."),
        Fault::Download => format!("A ride did not download in full ({why})."),
        Fault::Device => format!("The bike computer could not send a ride ({why})."),
        Fault::Receipt => format!("The bike computer did not confirm a ride ({why})."),
        Fault::Cut => return "A long ride waits for you to open VANA.".into(),
        Fault::Cloud => format!("The cloud refused a file ({why})."),
    };
    match b.due(now_ms) {
        true => format!("{sentence} Trying again soon."),
        false => format!("{sentence} Trying again at {}.", when(b.next_ms, now_ms, utc_offset_min)),
    }
}

fn syncing(r: &Running) -> String {
    match r.step {
        Phase::Rides if r.total > 0 => format!("Syncing rides · {} of {}", (r.done + 1).min(r.total), r.total),
        Phase::Rides => "Syncing rides".into(),
        Phase::Workout => "Syncing the workout".into(),
    }
}

fn when(ms: f64, now_ms: f64, utc_offset_min: i64) -> String {
    let local = |ms: f64| Civil::of(ms as i64 / 1000 + utc_offset_min * 60);
    let (c, now) = (local(ms), local(now_ms));
    if (c.year, c.month, c.day) == (now.year, now.month, now.day) {
        c.clock()
    } else {
        format!("{} {} {}, {}", c.weekday(), c.day, c.month_name(), c.clock())
    }
}

fn rides(m: &Manifest, cloud: bool) -> String {
    let kept = m.rides.values().filter(|r| matches!(r, RideEntry::Kept { .. })).count();
    let skipped = m.rides.values().filter(|r| matches!(r, RideEntry::Refused { .. })).count();
    let waiting = m.rides.values().filter(|r| matches!(r, RideEntry::Waiting(_))).count();
    let uploading = m.rides.values().filter(|r| matches!(r, RideEntry::Kept { uploaded: false, .. })).count();
    let mut parts = Vec::new();
    match kept {
        0 if skipped == 0 && waiting == 0 => return "None yet".into(),
        0 => {}
        n => {
            parts.push(format!("{n} on phone"));
            parts.push(match (cloud, uploading) {
                (false, _) => "cloud not connected".into(),
                (true, 0) => "all in cloud".into(),
                (true, n) => format!("{n} uploading"),
            });
        }
    }
    if waiting > 0 {
        parts.push(format!("{waiting} waiting"));
    }
    if skipped > 0 {
        parts.push(format!("{skipped} skipped"));
    }
    parts.join(" · ")
}

fn workout(m: &Manifest, cloud: bool) -> String {
    match (&m.workout, &m.workout_refused) {
        (_, Some(_)) => "Refused by the bike computer".into(),
        (Some(w), None) => format!("{} on bike", w.name),
        (None, None) if cloud => "None from the cloud".into(),
        (None, None) => "Cloud not connected".into(),
    }
}
