use super::pairing::{Bonding, Discovery, Heard, Pairing, SheetFailure};
use super::state::{view, Companion, Event, Link, Peer, Phase, Problem, Radio, Running, Sync};
use super::sync::Manifest;

const NOW_MS: f64 = 1_795_500_720_000.0;

fn peer(channel: Option<u32>, pass: Option<(Phase, u32, u32)>) -> Link {
    Link::Connected(Peer { channel, pass: pass.map(|(step, done, total)| Running { step, done, total }), ..Peer::default() })
}

fn links() -> Vec<(&'static str, Link)> {
    vec![
        ("off", Link::NoBluetooth(Radio::Off)),
        ("unauthorized", Link::NoBluetooth(Radio::Unauthorized)),
        ("unsupported", Link::NoBluetooth(Radio::Unsupported)),
        ("searching", Link::Searching),
        ("connected", peer(None, None)),
        ("ready", peer(Some(1), None)),
        ("rides", peer(Some(1), Some((Phase::Rides, 1, 5)))),
        ("workout", peer(Some(1), Some((Phase::Workout, 0, 1)))),
    ]
}

fn name(link: &Link) -> &'static str {
    match link {
        Link::NoBluetooth(Radio::Off) => "off",
        Link::NoBluetooth(Radio::Unauthorized) => "unauthorized",
        Link::NoBluetooth(Radio::Unsupported) => "unsupported",
        Link::Searching => "searching",
        Link::Connected(p) => match (p.channel, p.pass) {
            (None, _) => "connected",
            (Some(2), _) => "channel 2",
            (Some(_), None) => "ready",
            (Some(_), Some(r)) => match r.step {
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
    let events = [Event::PoweredOn, Event::PoweredOff(Radio::Off), Event::Connected, Event::Disconnected("let go".into()), Event::Opened(2), Event::Closed(1)];
    #[rustfmt::skip]
    let want: &[(&str, [&str; 6])] = &[
        ("off", ["searching", "off", "connected", "off", "off", "off"]),
        ("unauthorized", ["searching", "off", "connected", "unauthorized", "unauthorized", "unauthorized"]),
        ("unsupported", ["searching", "off", "connected", "unsupported", "unsupported", "unsupported"]),
        ("searching", ["searching", "off", "connected", "searching", "searching", "searching"]),
        ("connected", ["connected", "off", "connected", "searching", "channel 2", "connected"]),
        ("ready", ["ready", "off", "ready", "searching", "channel 2", "connected"]),
        ("rides", ["rides", "off", "rides", "searching", "channel 2", "connected"]),
        ("workout", ["workout", "off", "workout", "searching", "channel 2", "connected"]),
    ];
    let mut got = Vec::new();
    for (row, _) in links() {
        let mut out = [""; 6];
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
    link.on(Event::Disconnected("let go".into()));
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
    Companion { pairing: Pairing::at(Bonding::Bonded, Discovery::Scan), link, sync, ..Companion::default() }
}

#[test]
fn every_link_and_sync_as_the_device_tab_says_it() {
    let syncs = [
        ("never", Sync::Idle { last_ms: None }),
        ("synced", Sync::Idle { last_ms: Some(NOW_MS - 60_000.0) }),
        ("failed", Sync::Failed { at_ms: NOW_MS, why: Problem::Storage("disk full".into()) }),
    ];
    let failure = "This phone could not save a file (disk full).";
    for (row, _) in links() {
        for (s, sync) in &syncs {
            let link = links().into_iter().find(|(n, _)| *n == row).unwrap().1;
            let v = view(&paired(link, sync.clone()), &Manifest::default(), NOW_MS, 0);
            assert!(v.paired && !v.again);
            let (status, connected) = match row {
                "off" | "unauthorized" | "unsupported" => ("Bluetooth Off", false),
                "searching" => ("Not Connected", false),
                _ => ("Connected", true),
            };
            let ready = matches!(row, "ready" | "rides" | "workout");
            let line = match (row, *s) {
                ("off", _) => "Turn on Bluetooth",
                ("unauthorized", _) => "Allow Bluetooth for VANA in Settings",
                ("unsupported", _) => "Bluetooth needs the VANA phone app",
                ("rides", _) => "Syncing rides · 2 of 5",
                ("workout", _) => "Syncing the workout",
                (_, "synced") => "Synced 06:11",
                (_, "failed") => failure,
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
fn every_bonding_without_a_bond_as_the_device_tab_says_it() {
    use Bonding::*;
    const SCAN: Discovery = Discovery::Scan;
    const SHEET: Discovery = Discovery::Sheet { accessory: false };
    let pairing = "Tap Pair when your phone asks. The bike computer shows the same code.";
    let kept = "The bike computer was not reached and still knows this phone. On it, open Phone and tap Forget.";
    let refused = "The bike computer did not pair. On it, open Phone and tap Forget, then tap Pair Again.";
    #[rustfmt::skip]
    let want = [
        (Unpaired, SCAN, "Not Paired", "Bring the bike computer close and keep VANA open.", false, false),
        (Unpaired, SHEET, "Not Paired", "Bring the bike computer close and tap Pair Again.", false, true),
        (Offering, SHEET, "Not Paired", "Tap Set Up on the card your phone shows.", false, true),
        (Replacing, SHEET, "Not Paired", "Your phone is removing the old pairing. The card to set it up comes next.", false, true),
        (Confirming, SCAN, "Pairing", pairing, false, false),
        (Confirming, SHEET, "Pairing", "Tap Confirm Code when your phone asks. The bike computer shows the same code.", false, false),
        (Lost, SCAN, "Not Paired", "The bike computer forgot this phone. In your phone’s Bluetooth settings, forget Bike Computer, then tap Pair Again.", true, true),
        (Lost, SHEET, "Not Paired", "The bike computer forgot this phone. Tap Pair Again to set it up once more.", true, true),
        (Refused, SCAN, "Not Paired", refused, true, true),
        (Refused, SHEET, "Not Paired", refused, true, true),
        (Forgotten(Heard::Forgot), SCAN, "Not Paired", "Forgotten. To pair again, forget Bike Computer in your phone’s Bluetooth settings, then tap Pair Again.", false, true),
        (Forgotten(Heard::Forgot), SHEET, "Not Paired", "Forgotten. Tap Pair Again to set the bike computer up once more.", false, true),
        (Forgotten(Heard::Kept), SCAN, "Not Paired", kept, true, true),
        (Forgotten(Heard::Kept), SHEET, "Not Paired", kept, true, true),
    ];
    for (bond, discovery, status, line, failed, again) in want {
        let c = Companion { pairing: Pairing::at(bond, discovery), link: peer(None, None), ..Companion::default() };
        let v = view(&c, &Manifest::default(), NOW_MS, 0);
        let sheet = discovery != SCAN;
        assert_eq!(
            (v.paired, v.status.as_str(), v.line.as_str(), v.failed, v.again, v.sheet),
            (false, status, line, failed, again, sheet),
            "{bond:?} {discovery:?}"
        );
    }
    let failure = SheetFailure { domain: "ASErrorDomain".into(), code: 550 };
    let mut c = Companion { pairing: Pairing::at(Unpaired, SHEET), ..Companion::default() };
    c.pairing.sheet_failed = Some(failure);
    let v = view(&c, &Manifest::default(), NOW_MS, 0);
    assert_eq!((v.line.as_str(), v.failed, v.again), ("Your phone did not show the pairing card (ASErrorDomain 550). Tap Pair Again.", true, true), "the sheet's failure, while unpaired");
    let c = Companion { link: Link::NoBluetooth(Radio::Off), ..Companion::default() };
    assert_eq!(view(&c, &Manifest::default(), NOW_MS, 0).line, "Turn on Bluetooth", "the radio comes first");
}

#[test]
fn a_sync_on_another_day_names_the_day() {
    let c = paired(Link::Searching, Sync::Idle { last_ms: Some(NOW_MS - 2.0 * 86_400_000.0) });
    assert_eq!(view(&c, &Manifest::default(), NOW_MS, 60).line, "Synced Sun 22 Nov, 07:12");
}
