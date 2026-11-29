use super::link::tests::pairing;
use super::link::Session;
use super::state::{view, Channel, Companion, Event, Link, Peer, Phase, Problem, Radio, Running, Sync, With};
use super::sync::Manifest;

const NOW_MS: f64 = 1_795_500_720_000.0;

fn session() -> Session {
    Session::open(&pairing(), &[0; 16], &[0; 16])
}

fn peer(channel: Channel, pass: Option<(Phase, u32, u32)>) -> Link {
    Link::Connected(Peer { channel, pass: pass.map(|(step, done, total)| Running { step, done, total }), ..Peer::default() })
}

fn ready() -> Channel {
    Channel::Ready { channel: 1, session: session() }
}

fn links() -> Vec<(&'static str, Link)> {
    vec![
        ("off", Link::NoBluetooth(Radio::Off)),
        ("unauthorized", Link::NoBluetooth(Radio::Unauthorized)),
        ("unsupported", Link::NoBluetooth(Radio::Unsupported)),
        ("searching", Link::Searching),
        ("connected", peer(Channel::Closed, None)),
        ("channel", peer(Channel::Open { channel: 1, nonce_p: [0; 16] }, None)),
        ("hello", peer(Channel::Hello { channel: 1, nonce_p: [0; 16], with: With::Saved }, None)),
        ("clock", peer(Channel::Proving { channel: 1, session: session(), with: With::Saved }, None)),
        ("ready", peer(ready(), None)),
        ("rides", peer(ready(), Some((Phase::Rides, 1, 5)))),
        ("workout", peer(ready(), Some((Phase::Workout, 0, 1)))),
    ]
}

fn name(link: &Link) -> &'static str {
    match link {
        Link::NoBluetooth(Radio::Off) => "off",
        Link::NoBluetooth(Radio::Unauthorized) => "unauthorized",
        Link::NoBluetooth(Radio::Unsupported) => "unsupported",
        Link::Searching => "searching",
        Link::Connected(p) => match (&p.channel, p.pass) {
            (Channel::Closed, _) => "connected",
            (Channel::Open { channel: 2, .. }, _) => "channel 2",
            (Channel::Open { .. }, _) => "channel",
            (Channel::Hello { .. }, _) => "hello",
            (Channel::Proving { .. }, _) => "clock",
            (Channel::Ready { .. }, None) => "ready",
            (Channel::Ready { .. }, Some(r)) => match r.step {
                Phase::Rides => "rides",
                Phase::Workout => "workout",
            },
        },
    }
}

/// A channel opens and closes inside the link; only the peripheral's
/// disconnect or the radio ends the link.
#[test]
fn every_link_under_every_event() {
    let events = [
        Event::PoweredOn,
        Event::PoweredOff(Radio::Off),
        Event::Connected,
        Event::Disconnected,
        Event::Opened { channel: 1, nonce_p: [0; 16] },
        Event::Opened { channel: 2, nonce_p: [0; 16] },
        Event::Closed(1),
    ];
    #[rustfmt::skip]
    let want: &[(&str, [&str; 7])] = &[
        ("off", ["searching", "off", "connected", "off", "off", "off", "off"]),
        ("unauthorized", ["searching", "off", "connected", "unauthorized", "unauthorized", "unauthorized", "unauthorized"]),
        ("unsupported", ["searching", "off", "connected", "unsupported", "unsupported", "unsupported", "unsupported"]),
        ("searching", ["searching", "off", "connected", "searching", "searching", "searching", "searching"]),
        ("connected", ["connected", "off", "connected", "searching", "channel", "channel 2", "connected"]),
        ("channel", ["channel", "off", "channel", "searching", "channel", "channel 2", "connected"]),
        ("hello", ["hello", "off", "hello", "searching", "hello", "channel 2", "connected"]),
        ("clock", ["clock", "off", "clock", "searching", "clock", "channel 2", "connected"]),
        ("ready", ["ready", "off", "ready", "searching", "ready", "channel 2", "connected"]),
        ("rides", ["rides", "off", "rides", "searching", "rides", "channel 2", "connected"]),
        ("workout", ["workout", "off", "workout", "searching", "workout", "channel 2", "connected"]),
    ];
    let mut got = Vec::new();
    for (row, _) in links() {
        let mut out = [""; 7];
        for (i, event) in events.iter().enumerate() {
            let mut link = links().into_iter().find(|(n, _)| *n == row).unwrap().1;
            link.on(event.clone());
            out[i] = name(&link);
        }
        got.push((row, out));
    }
    assert_eq!(got, want);
}

#[test]
fn a_revision_is_the_connected_peers_and_a_new_link_starts_without_one() {
    let mut link = Link::Searching;
    link.on(Event::Revision(4));
    assert_eq!(name(&link), "searching");
    link.on(Event::Connected);
    link.on(Event::Revision(4));
    assert_eq!(link.peer().unwrap().revision, Some(4));
    link.on(Event::Disconnected);
    link.on(Event::Connected);
    assert_eq!(link.peer().unwrap().revision, None, "each link reads the revision again");
}

fn running(link: &Link) -> Option<Running> {
    match link {
        Link::Connected(p) => p.pass,
        _ => None,
    }
}

#[test]
fn a_pass_ends_with_its_channel() {
    for (row, mut link) in links() {
        link.on(Event::Closed(1));
        assert_eq!(running(&link), None, "{row}: a closed channel ends the pass");
        link.progress(|r| r.done += 1);
        assert_eq!(running(&link), None, "{row}: progress has nowhere to go without a channel");
    }
}

fn paired(link: Link, sync: Sync) -> Companion {
    let mut c = Companion { link, sync, ..Companion::default() };
    c.pairing.saved = Some(pairing());
    c
}

/// The peripheral's connection alone shows Connected: no handshake gates it.
#[test]
fn every_link_and_sync_as_the_device_tab_says_it() {
    let syncs = [
        ("never", Sync::Idle { last_ms: None }),
        ("synced", Sync::Idle { last_ms: Some(NOW_MS - 60_000.0) }),
        ("failed", Sync::Failed { at_ms: NOW_MS, why: Problem::Refused }),
    ];
    let refused = "The bike computer refused this iPhone. Pair it again.";
    for (row, _) in links() {
        for (s, sync) in &syncs {
            let link = links().into_iter().find(|(n, _)| *n == row).unwrap().1;
            let v = view(&paired(link, sync.clone()), &Manifest::default(), NOW_MS, 0);
            assert!(v.paired && v.id == "c6060001");
            let (status, connected) = match row {
                "off" | "unauthorized" | "unsupported" => ("Bluetooth Off", false),
                "searching" => ("Not Connected", false),
                _ => ("Connected", true),
            };
            let ready = matches!(row, "ready" | "rides" | "workout");
            let line = match (row, *s) {
                ("off", _) => "Turn on Bluetooth",
                ("unauthorized", _) => "Allow Bluetooth for VANA in Settings",
                ("unsupported", _) => "Bluetooth needs the iPhone app",
                ("rides", _) => "Syncing rides · 2 of 5",
                ("workout", _) => "Syncing the workout",
                (_, "synced") => "Synced 06:11",
                (_, "failed") => refused,
                ("searching", _) => "Looking for your bike computer",
                _ => "Not synced yet",
            };
            let failed = *s == "failed" && !matches!(row, "off" | "unauthorized" | "unsupported" | "rides" | "workout");
            assert_eq!(
                (v.status.as_str(), v.line.as_str(), v.connected, v.ready, v.failed),
                (status, line, connected, ready, failed),
                "{row} {s}"
            );
        }
    }
}

#[test]
fn unpaired_and_pairing() {
    let v = view(&Companion::default(), &Manifest::default(), NOW_MS, 0);
    assert_eq!((v.paired, v.status.as_str(), v.line.as_str(), v.id.as_str()), (false, "Not Paired", "Pair with your bike computer", ""));
    let mut c = Companion::default();
    c.pairing.pending = Some(super::state::Pending { pairing: pairing(), since_ms: NOW_MS });
    let v = view(&c, &Manifest::default(), NOW_MS, 0);
    assert_eq!((v.paired, v.line.as_str(), v.id.as_str()), (true, "Pairing with your bike computer", ""), "no id until the device takes it");
}

#[test]
fn a_sync_on_another_day_names_the_day() {
    let c = paired(Link::Searching, Sync::Idle { last_ms: Some(NOW_MS - 2.0 * 86_400_000.0) });
    assert_eq!(view(&c, &Manifest::default(), NOW_MS, 60).line, "Synced Sun 22 Nov, 07:12");
}
