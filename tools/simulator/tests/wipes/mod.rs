#![allow(dead_code)]

use device_api::input::Role;
use device_api::storage::Region;
use firmware_services::volume;
use shell_simulator::bulk::Presence;
use shell_simulator::sim::{Sim, seconds};
use vana::app::{HOLD_GAP_MS, INTENT_IDLE_RECORD};
use vana::screens::workout::Page;

pub const ACT: Role = Role::Act;
pub const BACK: Role = Role::Back;

pub fn field<'a>(status: &'a str, name: &str) -> &'a str {
    status
        .split_whitespace()
        .find_map(|f| f.strip_prefix(name).and_then(|f| f.strip_prefix('=')))
        .unwrap_or_else(|| panic!("{name} in {status}"))
}

pub fn flash(sim: &mut Sim) -> (Vec<u8>, Vec<u8>) {
    (
        sim.device.media.contents(Region::Configuration),
        sim.device.media.contents(Region::Data),
    )
}

pub fn store_traces(sim: &mut Sim) -> Vec<(String, Vec<u8>)> {
    let names = store_names(sim).expect("STORE mounts");
    names
        .into_iter()
        .map(|name| {
            let bytes = sim.store_file(&name).expect("a trace reads whole");
            (name, bytes)
        })
        .collect()
}

fn store_names(sim: &mut Sim) -> Option<Vec<String>> {
    use firmware_services::store;
    let mut sector = [0u8; 512];
    let mut media = sim.device.bulk.host();
    let mut traces = volume::open(&mut media, &volume::STORE, &mut sector).ok()?;
    let mounted = store::mount(&mut traces, &mut sector).ok()?;
    let mut names = Vec::new();
    mounted
        .list(&mut traces, &store::Dir::ROOT, &mut sector, |entry| {
            names.push(entry.name.as_str().to_string())
        })
        .ok()?;
    Some(names)
}

pub fn wait_for_offer(sim: &mut Sim) {
    sim.wait_for("FORMAT STORAGE?", seconds(20))
        .expect("the offer");
    sim.advance(2 * HOLD_GAP_MS);
}

pub fn wait_for_restart(sim: &mut Sim, boot: u32) {
    for _ in 0..seconds(60) / 100 {
        if sim.device.boot != boot {
            sim.wait_usable();
            return;
        }
        sim.advance(100);
    }
    panic!("no restart; screen:\n{}", sim.screen().text());
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WipeEnded {
    Restarted,
    JournalEmptied,
}

pub fn wait_for_the_wipe(sim: &mut Sim, boot: u32) -> WipeEnded {
    for _ in 0..seconds(60) / 100 {
        if sim.device.boot != boot {
            sim.wait_usable();
            return WipeEnded::Restarted;
        }
        let page = sim.device.sdk.page();
        if page == Page::Home && field(&health(sim), "state") != "running" {
            return WipeEnded::JournalEmptied;
        }
        sim.advance(100);
    }
    panic!("the wipe never ended; screen:\n{}", sim.screen().text());
}

pub fn health(sim: &mut Sim) -> String {
    let (status, health) = sim.command("FORMAT");
    assert_eq!(status, "OK");
    health
}

pub fn device_with_a_ride_on_internal_flash(name: &str) -> (Sim, String) {
    let mut sim = Sim::named(name);
    sim.discard_recording();
    sim.fit_bulk(Presence::Ready);
    sim.format_rides();
    sim.format_files();
    sim.format_store();
    let mut sim = sim.boot();
    sim.start_ride();
    sim.ride_at(30.0, 200.0, 140.0, 90.0);
    sim.advance(seconds(30));
    sim.stop_ride();
    sim.done();
    sim.start_ride();
    sim.advance(seconds(10));
    sim.fail_bulk(0, 0);
    sim.advance(seconds(20));
    sim.stop_ride();
    sim.done();
    sim.cut_power();
    sim.wait_usable();
    let (_, status) = sim.command("RIDE INTERNAL STATUS");
    let slots = field(&status, "slot").to_string();
    (sim, slots)
}

pub fn device_with_a_full_internal_journal(name: &str) -> (Sim, String) {
    use device_api::storage::OwnedFlash;
    let (mut sim, slots) = device_with_a_ride_on_internal_flash(name);
    let used = slots.parse::<usize>().unwrap() * vana_domain::ride::log::SLOT_SIZE;
    let rest = shell_simulator::storage::DATA_BYTES - used;
    sim.device
        .media
        .untapped()
        .program(Region::Data, used, &vec![0; rest])
        .unwrap();
    sim.cut_power();
    sim.wait_usable();
    let slots = internal_slots(&mut sim);
    assert_eq!(
        slots,
        (shell_simulator::storage::DATA_BYTES / vana_domain::ride::log::SLOT_SIZE).to_string(),
        "every sector holds data"
    );
    (sim, slots)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AfterCut {
    Offered,
    /// `resumed`: the boot finished a pending wipe.
    Usable {
        resumed: bool,
    },
}

impl AfterCut {
    #[track_caller]
    pub fn resumed(self) -> bool {
        match self {
            AfterCut::Usable { resumed } => resumed,
            AfterCut::Offered => panic!("no offer"),
        }
    }
}

#[track_caller]
pub fn boots_after_a_cut(sim: &mut Sim, what: &str) -> AfterCut {
    let due = intent_pending(sim) != 0;
    for _ in 0..seconds(60) / 100 {
        if sim.screen().contains("FORMAT STORAGE?") {
            assert!(!due, "{what}: the offer appeared");
            sim.advance(2 * HOLD_GAP_MS);
            return AfterCut::Offered;
        }
        let page = sim.device.sdk.page();
        if page == Page::Home && field(&health(sim), "state") == "idle" {
            return AfterCut::Usable { resumed: due };
        }
        sim.advance(100);
    }
    panic!("{what}: never usable; screen:\n{}", sim.screen().text());
}

#[track_caller]
pub fn assert_intent_settled(sim: &mut Sim, what: &str) {
    use firmware_services::storage::{Held, Journal};
    let mut journal = Journal::new(sim.device.media.untapped(), Region::Intent);
    for sector in 0..2 {
        let mut payload = [0; 2];
        let held = journal.held(sector, &mut payload);
        assert!(
            held == Ok(Held::Blank)
                || (matches!(held, Ok(Held::Committed(_))) && payload == INTENT_IDLE_RECORD),
            "{what}: intent sector {sector} {held:?} {payload:?}"
        );
    }
}

pub fn intent_pending(sim: &mut Sim) -> u8 {
    use firmware_services::storage::{Held, Journal};
    let (_, image) = sim.device.media.image().expect("memory media");
    let flash = shell_simulator::storage::FileFlash::from_image(0, image);
    let mut journal = Journal::new(flash, Region::Intent);
    let mut pending = 0;
    for sector in 0..2 {
        let mut payload = [0; 2];
        if matches!(journal.held(sector, &mut payload), Ok(Held::Committed(_)))
            && payload[0] == INTENT_IDLE_RECORD[0]
        {
            pending |= payload[1];
        }
    }
    pending
}

pub fn internal_slots(sim: &mut Sim) -> String {
    let (_, status) = sim.command("RIDE INTERNAL STATUS");
    field(&status, "slot").to_string()
}
