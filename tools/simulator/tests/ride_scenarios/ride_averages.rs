use super::*;

/// The averages a page shows, top to bottom and left to right: on the main
/// page power, heart, speed and cadence; on the climb page power, heart and
/// cadence.
fn averages(sim: &Sim) -> Vec<f64> {
    let mut runs: Vec<_> = sim
        .screen()
        .frame()
        .read()
        .into_iter()
        .filter(|run| run.text.starts_with("AVG "))
        .collect();
    runs.sort_by_key(|run| (run.y, run.x));
    runs.iter()
        .map(|run| {
            run.text["AVG ".len()..]
                .parse()
                .unwrap_or_else(|_| panic!("{:?}; screen:\n{}", run.text, sim.screen().text()))
        })
        .collect()
}

#[track_caller]
fn expect_averages(sim: &mut Sim, want: &[(f64, f64)]) {
    let shown = averages(sim);
    assert_eq!(
        shown.len(),
        want.len(),
        "{shown:?}; screen:\n{}",
        sim.screen().text()
    );
    for (&value, &(expected, tolerance)) in shown.iter().zip(want) {
        assert!(
            (value - expected).abs() <= tolerance,
            "AVG {value}, expected {expected} ± {tolerance}: {shown:?}"
        );
    }
    sim.note(NoteKind::Check, format!("averages {shown:?}"));
}

/// The rider stands still while paused, so riding on does not resume the
/// ride before the press; the sensors meanwhile read what no recorded
/// second does.
fn stand(sim: &mut Sim) {
    sim.ride_at(0.0, 0.0, 100.0, 0.0);
}

fn ride(sim: &mut Sim) {
    sim.ride_at(30.0, 200.0, 140.0, 90.0);
}

#[test]
fn the_averages_count_the_ridden_seconds_and_skip_the_pauses() {
    let mut sim = rider();
    sim.pair(&["HEART RATE", "POWER METER", "SPEED/CAD"]);
    ride(&mut sim);
    sim.start_ride();
    sim.advance(minutes(2));
    ride_page(&mut sim, "ride/main");
    let steady = [(200.0, 1.0), (140.0, 1.0), (30.0, 0.3), (90.0, 1.0)];
    // Power and heart are filled with their zones; the corner of speed and
    // cadence stays secondary beside their coloured readings.
    expect_averages(&mut sim, &steady);
    let screen = sim.screen();
    let grey: Vec<_> = screen
        .frame()
        .read()
        .into_iter()
        .filter(|run| run.text.starts_with("AVG ") && run.color == SECONDARY)
        .collect();
    assert_eq!(grey.len(), 2, "{grey:?}");
    sim.checkpoint("avg main after two steady minutes");

    // A minute's manual pause with power off and the heart easing.
    stand(&mut sim);
    sim.advance(seconds(3));
    sim.pause_ride();
    sim.advance(minutes(1));
    ride(&mut sim);
    sim.resume_ride();
    sim.advance(minutes(1));
    ride_page(&mut sim, "ride/main");
    // Had the paused minute counted, power would read about 133 and heart
    // about 127. The seconds slowing to a stand before the press were
    // recorded: their power zeros count, standing is not moving time, and
    // cadence counts only the turning cranks.
    expect_averages(
        &mut sim,
        &[(196.0, 4.0), (139.0, 2.0), (30.0, 0.6), (90.0, 2.0)],
    );
    sim.checkpoint("avg main after a manual pause");

    // A minute's stop that auto-pauses.
    stand(&mut sim);
    sim.wait_for("Auto paused", seconds(20)).unwrap();
    sim.advance(minutes(1));
    ride(&mut sim);
    sim.wait_for("AUTO RESUME", seconds(15)).unwrap();
    sim.advance(minutes(1));
    ride_page(&mut sim, "ride/main");
    let after = [(190.0, 8.0), (138.0, 3.0), (30.0, 0.8), (90.0, 2.0)];
    expect_averages(&mut sim, &after);
    sim.checkpoint("avg main after an auto pause");

    // The climb page shows the same averages of power, heart and cadence.
    let main = averages(&sim);
    ride_page(&mut sim, "ride/climb");
    let climb = averages(&sim);
    assert_eq!(
        climb,
        [main[0], main[1], main[3]],
        "climb {climb:?}, main {main:?}"
    );
    sim.checkpoint("avg climb page");
}
