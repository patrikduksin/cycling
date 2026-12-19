//! A companion that never sends the pressure page, as one C606 unit's
//! does: it starts degraded, and the power button still turns it off and on,
//! from battery and from charging standby.
use super::*;
use device_api::sensors::Startup;
use shell_simulator::devices::{READY_WAIT_MS, RECOVER_MS};

fn pressureless() -> Sim {
    let mut sim = Sim::new();
    sim.device.sim_mut().companion.pressure_page = false;
    sim.cut_power();
    sim.wait_usable();
    assert_eq!(sim.device.sim().startup, Startup::RunningDegraded);
    sim
}

fn turn_off(sim: &mut Sim) {
    sim.press(Role::Back);
    sim.expect_text("TURN OFF");
    sim.press(Role::Act);
    sim.advance(seconds(2));
    assert!(sim.is_off(), "still on: {}", sim.screen().text());
}

#[test]
fn without_the_pressure_page_the_top_left_wakes_charging_standby() {
    let mut sim = pressureless();
    sim.set_battery(64, true);
    sim.advance(seconds(2));
    turn_off(&mut sim);
    assert!(sim.device.charging_standby(), "off on USB rests in standby");
    sim.expect_text("CHARGING");
    sim.checkpoint("off on USB: the charge");
    let standby = sim.device.boot;
    let usable = sim.turn_on();
    assert!(
        usable <= READY_WAIT_MS + seconds(2),
        "Home {usable} ms after the press"
    );
    assert!(sim.on_home(), "{}", sim.screen().text());
    assert_eq!(sim.device.boot, standby, "the wake keeps the session");
    assert_eq!(sim.device.sim().startup, Startup::RunningDegraded);
    sim.checkpoint("woken without the pressure page");
    turn_off(&mut sim);
    assert!(sim.device.charging_standby(), "it turns off again");
}

#[test]
fn without_the_pressure_page_it_turns_off_and_on_on_battery() {
    let mut sim = pressureless();
    turn_off(&mut sim);
    assert!(sim.device.off, "off on battery has no power");
    sim.checkpoint("off on battery");
    sim.advance(minutes(1));
    sim.turn_on();
    assert!(sim.on_home(), "{}", sim.screen().text());
    assert_eq!(sim.device.sim().startup, Startup::RunningDegraded);
    sim.checkpoint("on again without the pressure page");
    turn_off(&mut sim);
    assert!(sim.device.off, "it turns off again");
}

#[test]
fn a_wake_that_cannot_recover_restarts_and_the_power_button_still_works() {
    let mut sim = pressureless();
    sim.device.sim_mut().companion.wake_stalls = true;
    sim.set_battery(64, true);
    sim.advance(seconds(2));
    turn_off(&mut sim);
    assert!(sim.device.charging_standby());
    let standby = sim.device.boot;
    sim.hold(Role::Back, seconds(2));
    assert!(!sim.is_off(), "the hold starts a wake");
    // The wake never sees the companion start: recovery gives up and the
    // main CPU restarts, as the console's RESTART does.
    sim.advance(RECOVER_MS);
    assert_ne!(sim.device.boot, standby, "the failed wake restarted");
    sim.wait_usable();
    assert!(sim.on_home(), "{}", sim.screen().text());
    assert_eq!(sim.device.sim().startup, Startup::RunningDegraded);
    sim.checkpoint("restarted after a failed wake");

    // It still turns off, and a later press wakes it.
    sim.device.sim_mut().companion.wake_stalls = false;
    turn_off(&mut sim);
    assert!(sim.device.charging_standby());
    let standby = sim.device.boot;
    sim.turn_on();
    assert!(sim.on_home(), "{}", sim.screen().text());
    assert_eq!(sim.device.boot, standby, "this wake keeps the session");
}
