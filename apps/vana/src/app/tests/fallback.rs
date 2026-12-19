//! The ride page's note that rides fall back to internal flash.
use super::recording::{FlakyBulk, tick_with};
use super::*;
use crate::app::presentation::{Fallback, TOAST_MS, storage_note};
use crate::screens::workout::Page;
use std::string::String;
use vana_domain::ride::current::Request;
use vana_domain::ride::log::Status;
use vana_draw::chrome::{Toast, Tone};

fn said(toast: Option<Toast>) -> Option<(String, Tone)> {
    toast.map(|toast| {
        (
            String::from_utf8(toast.text().to_vec()).unwrap(),
            toast.tone,
        )
    })
}

/// What the ride page says after a pass and its frame's announcement at
/// `now`.
fn shown(
    runtime: &mut Runtime,
    journal: &mut Journal,
    bulk: &mut FlakyBulk,
    now: u64,
) -> Option<(String, Tone)> {
    tick_with(runtime, journal, bulk, now);
    runtime.announce_ride(now);
    said(runtime.toast(now))
}

fn warn(text: &str) -> Option<(String, Tone)> {
    Some((text.into(), Tone::Warn))
}

/// Passes from `now` until the shown ride is `status`, then what the ride
/// page says as it becomes so.
fn until(
    runtime: &mut Runtime,
    journal: &mut Journal,
    bulk: &mut FlakyBulk,
    now: &mut u64,
    status: Status,
) -> Option<(String, Tone)> {
    let start = *now;
    loop {
        let seen = shown(runtime, journal, bulk, *now);
        if runtime.ride.active().status() == status {
            return seen;
        }
        *now += 100;
        assert!(*now < start + 10_000, "never {status:?}");
    }
}

/// Bulk media that cannot take rides is named on the ride page by a warning
/// toast for 5 s as a ride starts, pauses or resumes, and for as long as no
/// ride is open; a failed write on internal flash is never hidden.
#[test]
fn rides_falling_back_to_internal_flash_are_named_as_the_ride_changes() {
    let mut journal = Journal::erased();
    // Never formatted: rides go to internal flash until it is initialized.
    let mut bulk = FlakyBulk {
        sectors: std::collections::BTreeMap::new(),
        fail: false,
    };
    let mut runtime = booted(Profile::HeartRate);
    let mut now = 0;
    while runtime.ride.internal().status() == Status::Scanning
        || runtime.ride.bulk().status() == Status::Scanning
    {
        tick_with(&mut runtime, &mut journal, &mut bulk, now);
    }
    assert!(runtime.ride.fallback());
    runtime.navigation.go(To::Page(Page::Ride));
    let (journal, bulk) = (&mut journal, &mut bulk);
    assert_eq!(shown(&mut runtime, journal, bulk, now), warn("READY INT"));
    now += 60_000;
    assert_eq!(
        shown(&mut runtime, journal, bulk, now),
        warn("READY INT"),
        "outside a ride the note stays"
    );

    let mut out = String::new();
    assert_eq!(
        runtime.command("RIDE START", journal, bulk, now, &mut out),
        "ACCEPTED"
    );
    let heard = until(&mut runtime, journal, bulk, &mut now, Status::Recording);
    assert_eq!(heard, Some(("RECORDING".into(), Tone::Good)));
    let started = now;
    // The note's 5 s start once the confirmation is gone.
    for at in [started + TOAST_MS, started + TOAST_MS + 4_900] {
        assert_eq!(
            shown(&mut runtime, journal, bulk, at),
            warn("RECORDING INT")
        );
    }
    let after = shown(&mut runtime, journal, bulk, started + TOAST_MS + 5_000);
    assert_ne!(after, warn("RECORDING INT"));
    now = started + 60_000;
    assert_eq!(shown(&mut runtime, journal, bulk, now), None);

    // Reading the status consumes the completion.
    runtime.command("RIDE STATUS", journal, bulk, now, &mut out);
    assert_eq!(
        runtime.command("RIDE PAUSE", journal, bulk, now, &mut out),
        "ACCEPTED"
    );
    let heard = until(&mut runtime, journal, bulk, &mut now, Status::Paused);
    assert_eq!(heard, warn("PAUSED INT"));
    let paused = now;
    assert_eq!(
        shown(&mut runtime, journal, bulk, paused + 4_900),
        warn("PAUSED INT")
    );
    now = paused + 5_000;
    assert_eq!(shown(&mut runtime, journal, bulk, now), None);

    // Reading the status consumes the completion.
    runtime.command("RIDE STATUS", journal, bulk, now, &mut out);
    assert_eq!(
        runtime.command("RIDE RESUME", journal, bulk, now, &mut out),
        "ACCEPTED"
    );
    let heard = until(&mut runtime, journal, bulk, &mut now, Status::Recording);
    assert_eq!(heard, Some(("RESUMED".into(), Tone::Good)));
    let resumed = now;
    for at in [resumed + TOAST_MS, resumed + TOAST_MS + 4_900] {
        assert_eq!(
            shown(&mut runtime, journal, bulk, at),
            warn("RECORDING INT")
        );
    }
    now = resumed + TOAST_MS + 5_000;
    assert_eq!(shown(&mut runtime, journal, bulk, now), None);

    // The bulk failure that moved a ride is what the fallback names; a
    // failed write on internal flash is never hidden behind its timer.
    let failed = Request::Completed(vana_domain::ride::recorder::ResultEvent {
        action: Some(vana_domain::ride::recorder::Action::Pause),
        token: 9,
        ok: false,
    });
    runtime.ride.set_request(failed, Medium::Bulk);
    assert_eq!(said(runtime.toast(now)), None);
    runtime.ride.set_request(failed, Medium::Internal);
    assert_eq!(
        said(runtime.toast(now)),
        Some(("WRITE FAILED".into(), Tone::Alert))
    );
    runtime.ride.set_request(Request::Idle, Medium::Internal);
    // Off the ride page nothing is shown.
    runtime.navigation.go(To::Page(Page::Home));
    assert!(runtime.toast(now).is_none());
}

/// Low storage and an unconfirmed ride outrank the fallback and never time
/// out; the note itself is timed only while a ride is open.
#[test]
fn low_storage_outranks_the_fallback_note_and_stays() {
    let note = |status, left_s, unsynced, fallback, auto_paused| {
        said(storage_note(
            status,
            left_s,
            unsynced,
            fallback,
            auto_paused,
        ))
    };
    let plenty = Some(2 * 3600);
    for fallback in [Fallback::No, Fallback::Fresh, Fallback::Told] {
        for (status, label) in [(Status::Recording, "REC"), (Status::Paused, "PAUSED")] {
            let low = std::format!("{label} 42M LEFT");
            assert_eq!(
                note(status, Some(42 * 60 + 59), true, fallback, false),
                warn(&low)
            );
            assert_eq!(
                note(status, plenty, true, fallback, false),
                warn("NOT SAVED")
            );
        }
    }
    let riding = [
        (Status::Recording, false, "RECORDING INT"),
        (Status::Paused, false, "PAUSED INT"),
        (Status::Paused, true, "AUTO PAUSED INT"),
    ];
    for (status, auto_paused, text) in riding {
        assert_eq!(
            note(status, plenty, false, Fallback::Fresh, auto_paused),
            warn(text)
        );
        assert_eq!(
            note(status, plenty, false, Fallback::Told, auto_paused),
            None
        );
        assert_eq!(note(status, plenty, false, Fallback::No, auto_paused), None);
    }
    for (status, text) in [
        (Status::Ready, "READY INT"),
        (Status::Saved, "SAVED INT"),
        (Status::Recovered, "RECOVERED INT"),
    ] {
        assert_eq!(
            note(status, plenty, false, Fallback::Told, false),
            warn(text)
        );
    }
    assert_eq!(
        note(Status::Recovered, plenty, false, Fallback::No, false),
        Some(("RIDE RECOVERED".into(), Tone::Info))
    );
}
