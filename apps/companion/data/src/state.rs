use crate::device::Civil;
use crate::shapes::Device;
use crate::sync::{Backoff, Fault, Manifest, RideEntry};
use serde_json::Value as Json;

#[derive(Default)]
pub struct Companion {
    pub bond: Bonding,
    pub link: Link,
    pub sync: Sync,
    pub cloud: Option<Account>,
    /// A screen on show asks the device: its channel stays open between passes.
    pub held: bool,
    /// The module pairs through iOS's accessory sheet: Pair Again shows it.
    pub sheet: bool,
    pub note: Option<String>,
}

pub struct Account(pub String);

/// Whether iOS and the bike computer share a bond. The first protected read
/// on a new link makes iOS pair by Numeric Comparison; the bike computer
/// confirms by itself, and the link is encrypted from then on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Bonding {
    /// No bike computer yet: the module looks for one by its sync service.
    #[default]
    Unpaired,
    /// Connected without a bond: iOS asks the rider to confirm the pairing.
    Pairing,
    Bonded,
    /// The bike computer dropped this iPhone's keys, from VANA or on its own
    /// Phone page. iOS keeps its copy until the rider forgets VANA in
    /// Settings, and the module stops looking until Pair Again.
    Lost,
    /// The bike computer would not pair: iOS forgot it while the bike
    /// computer kept its bond, or another iPhone holds that bond, and its
    /// pairing window is closed. The module stops looking until Pair Again.
    Refused,
}

/// Why Core Bluetooth failed a link for want of a bond.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unbond {
    /// `peerRemovedPairingInformation`: the bike computer lost the keys iOS holds.
    Removed,
    /// Pairing failed or was refused.
    Refused,
}

impl Bonding {
    pub fn on(self, event: &Event) -> Bonding {
        match (self, event) {
            (_, Event::Bonded) => Bonding::Bonded,
            (_, Event::Unbonded(Unbond::Removed)) => Bonding::Lost,
            (_, Event::Unbonded(Unbond::Refused)) => Bonding::Refused,
            (Bonding::Bonded, _) => Bonding::Bonded,
            (_, Event::Connected) => Bonding::Pairing,
            (Bonding::Pairing, Event::Disconnected | Event::PoweredOff(_)) => Bonding::Unpaired,
            (bonding, _) => bonding,
        }
    }

    /// The word the store keeps across launches; none for the states a
    /// launch starts over from.
    pub fn kept(self) -> Option<&'static str> {
        match self {
            Bonding::Unpaired | Bonding::Pairing => None,
            Bonding::Bonded => Some("bonded"),
            Bonding::Lost => Some("lost"),
            Bonding::Refused => Some("refused"),
        }
    }

    pub fn read(word: Option<&str>) -> Bonding {
        match word {
            Some("bonded") => Bonding::Bonded,
            Some("lost") => Bonding::Lost,
            Some("refused") => Bonding::Refused,
            _ => Bonding::Unpaired,
        }
    }

    /// The Device tab's line while there is no bond, and whether it is a
    /// failure. Through the accessory sheet, Pair Again shows the sheet, and
    /// iOS forgets the bike computer when VANA removes it.
    fn line(self, sheet: bool) -> (&'static str, bool) {
        match (self, sheet) {
            (Bonding::Unpaired, false) => ("Bring the bike computer close and keep VANA open.", false),
            (Bonding::Unpaired, true) => ("Bring the bike computer close and tap Pair Again.", false),
            (Bonding::Pairing, _) => ("Tap Pair when iOS asks. The bike computer shows the same code.", false),
            (Bonding::Lost, false) => ("The bike computer forgot this iPhone. In Settings, Bluetooth, forget VANA, then tap Pair Again.", true),
            (Bonding::Lost, true) => ("The bike computer forgot this iPhone. Tap Pair Again to set it up once more.", true),
            (Bonding::Refused, _) => ("The bike computer did not pair. On it, open Phone and tap Pair new, then tap Pair Again.", true),
            (Bonding::Bonded, _) => ("", false),
        }
    }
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
    /// The L2CAP channel open in this link, by the module's count.
    pub channel: Option<u32>,
    pub pass: Option<Running>,
    /// The phone set the device's clock on this link.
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
    Disconnected,
    /// A protected read answered: the link is encrypted under a bond.
    Bonded,
    Unbonded(Unbond),
    Revision(u32),
    Opened(u32),
    Closed(u32),
    /// The sync service iOS found lacks these characteristics: a layout it
    /// cached from an older firmware.
    Missing(String),
    /// The module pairs through iOS's accessory sheet.
    Sheet,
    /// What the module saw of the accessory sheet, shown while unpaired.
    Note(String),
}

impl Event {
    /// The event as the log says it.
    pub fn said(&self) -> String {
        match self {
            Event::PoweredOn => "bluetooth on".into(),
            Event::PoweredOff(radio) => format!("bluetooth {radio:?}").to_lowercase(),
            Event::Connected => "link connected".into(),
            Event::Disconnected => "link lost".into(),
            Event::Bonded => "link encrypted".into(),
            Event::Unbonded(Unbond::Removed) => "the bike computer removed the bond".into(),
            Event::Unbonded(Unbond::Refused) => "pairing failed".into(),
            Event::Revision(n) => format!("revision {n}"),
            Event::Opened(channel) => format!("channel {channel} opened"),
            Event::Closed(channel) => format!("channel {channel} closed"),
            Event::Missing(what) => format!("the sync service on this iPhone lacks {what}: iOS kept an older layout"),
            Event::Sheet => "pairs through the accessory sheet".into(),
            Event::Note(what) => format!("sheet: {what}"),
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
        if v.get("disconnected").is_some() {
            return Some(Event::Disconnected);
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
        if v.get("sheet").is_some() {
            return Some(Event::Sheet);
        }
        if let Some(what) = v["note"].as_str() {
            return Some(Event::Note(what.into()));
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

    /// The open channel.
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
            (Link::NoBluetooth(radio), Event::Disconnected) => Link::NoBluetooth(radio),
            (_, Event::Disconnected) => Link::Searching,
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
            (link, Event::Revision(_) | Event::Opened(_) | Event::Closed(_) | Event::Missing(_) | Event::Bonded | Event::Unbonded(_) | Event::Sheet | Event::Note(_)) => link,
        };
    }

    /// The peripheral went: it was forgotten.
    pub fn lost(&mut self) {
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
    let paired = c.bond == Bonding::Bonded;
    let (status, ink) = match (&c.link, c.bond) {
        (_, Bonding::Pairing) => ("Pairing", "vana.amber"),
        (_, Bonding::Unpaired | Bonding::Lost | Bonding::Refused) => ("Not Paired", "-exact-secondary-label"),
        (Link::NoBluetooth(_), Bonding::Bonded) => ("Bluetooth Off", "vana.red"),
        (Link::Searching, Bonding::Bonded) => ("Not Connected", "-exact-secondary-label"),
        (Link::Connected(_), Bonding::Bonded) => ("Connected", "vana.green"),
    };
    let failure = |why: &Problem| (why.sentence(), true);
    let waiting = manifest.waiting_ride().or(manifest.refused_upload()).map(|b| (wait_line(b, now_ms, utc_offset_min), b.fault != Fault::Cut));
    let (line, failed) = match (&c.link, &c.sync) {
        (Link::NoBluetooth(Radio::Off), _) => ("Turn on Bluetooth".into(), false),
        (Link::NoBluetooth(Radio::Unauthorized), _) => ("Allow Bluetooth for VANA in Settings".into(), false),
        (Link::NoBluetooth(Radio::Unsupported), _) => ("Bluetooth needs the iPhone app".into(), false),
        _ if !paired && c.note.is_some() => (c.note.clone().unwrap_or_default(), false),
        _ if !paired => {
            let (line, failed) = c.bond.line(c.sheet);
            (line.to_string(), failed)
        }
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
        again: matches!(c.bond, Bonding::Lost | Bonding::Refused) || (c.sheet && c.bond == Bonding::Unpaired),
        sheet: c.sheet,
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
