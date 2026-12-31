//! A Clear cut by power through the whole simulated device keeps every trace
//! in STORE decodable. The other cut cases run in memory in
//! `packages/firmware/vana/src/app/format/cuts.rs`.

mod wipes;

use shell_simulator::sim::seconds;
use wipes::*;

/// The intent's own writes: a cut after them leaves a wipe to resume.
const INTENT_WRITES: u32 = 3;

/// A Clear leaves STORE alone, and a resumed boot must not leave a trace
/// without its header.
#[test]
fn a_live_or_resumed_clear_keeps_every_trace_decodable_and_one_running() {
    let (mut sim, slots) = device_with_a_ride_on_internal_flash("clear-traces");
    let media = sim.media();
    for resumed in [false, true] {
        let what = if resumed { "resumed" } else { "live" };
        sim.restore_media(&media);
        sim.wait_usable();
        sim.advance(seconds(5));
        let before = sim.device.trace_file();
        assert!(before.is_some(), "{what}: a trace runs before the Clear");
        if resumed {
            sim.lose_power_at_flash_write(INTENT_WRITES + 1, 2048);
        }
        let boot = sim.device.boot;
        assert_eq!(
            sim.command(&format!("RIDE CLEAR CONFIRM {slots}")).0,
            "ACCEPTED"
        );
        if resumed {
            sim.advance(seconds(10));
            assert!(sim.power_lost(), "{what}: cut mid-wipe");
            sim.cut_power();
            assert!(boots_after_a_cut(&mut sim, what).resumed(), "{what}");
        } else {
            assert_eq!(wait_for_the_wipe(&mut sim, boot), WipeEnded::JournalEmptied);
            assert_eq!(sim.device.trace_file(), before, "{what}: the same file");
        }
        assert_eq!(internal_slots(&mut sim), "0", "{what}");
        sim.advance(seconds(5));
        assert!(
            sim.device.sync_trace(),
            "{what}: a trace runs after the wipe"
        );
        let traces = store_traces(&mut sim);
        assert!(traces.len() >= 2, "{what}: {} traces", traces.len());
        for (name, bytes) in traces {
            let decoded = firmware_services::trace::decode(&bytes).err();
            assert_eq!(decoded, None, "{what}: {name} of {} bytes", bytes.len());
        }
    }
}
