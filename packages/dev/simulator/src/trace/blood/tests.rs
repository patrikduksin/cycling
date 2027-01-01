use super::*;
use crate::trace::surgery;
use crate::twin::script::named;
use device_api::gps;
use device_api::input::{Edge, Point};
use firmware_services::trace::wire::{Wire, Writer};

fn session<'a>(events: impl IntoIterator<Item = Event<'a>>) -> Vec<u8> {
    let header = trace::Header {
        build: [0; 20],
        device: "c606",
        boot: 1,
        terrain: trace::origin::Found::Absent,
    };
    surgery::encode(&header, events)
}

fn call<'a>(
    buf: &'a mut [u8],
    now_ms: u64,
    capability: &str,
    method: &str,
    value: impl Wire<'a>,
) -> Event<'a> {
    let mut writer = Writer::new(buf, now_ms);
    value.put(&mut writer);
    let len = writer.written().unwrap();
    Event::Call(Call {
        method: named(capability, method).unwrap(),
        now_ms,
        body: &buf[..len],
    })
}

#[test]
fn both_recordings_keep_every_packet_button_and_ride_transition() {
    for (bytes, buttons, start, end) in [
        (
            include_bytes!("../../../tests/traces/laps-and-a-menu.trace").as_slice(),
            11,
            19410,
            106560,
        ),
        (
            include_bytes!("../../../tests/traces/power-dropout-after-descent.trace").as_slice(),
            13,
            20010,
            233010,
        ),
    ] {
        let run = translate(bytes).unwrap();
        let coverage = &run.coverage;
        assert_eq!(coverage.inputs["BUTTON"], buttons);
        assert!(coverage.inputs["GPS_FIX"] > 100);
        assert!(coverage.inputs["PRESSURE"] > 1000);
        assert_eq!(coverage.unsupported["Settings::load"], 1);
        assert!(!coverage.settings_replayed);
        assert_eq!(coverage.lost_blocks, 0);
        let mut packets = vec![];
        let mut rides = vec![];
        let mut at = 0;
        for event in trace::decode(bytes).unwrap().1 {
            match event {
                Event::Pass { now_ms } => at = now_ms,
                Event::RideState(ride) => rides.push((at, ride)),
                Event::Call(c) if c.method == named("Ant", "take_packet").unwrap() => {
                    let p = c.decode::<device_api::ant::Packet>().unwrap();
                    packets.push(format!(
                        "ANT_PAGE {} {}",
                        p.identity.device_type,
                        Hex(&p.data)
                    ));
                }
                _ => {}
            }
        }
        let mut last = 0;
        let mut shows = run.checks.iter();
        let mut pages = packets.iter();
        for line in run.script.lines() {
            let (time, command) = line.split_once(' ').unwrap();
            let at_ms = time.parse::<u64>().unwrap();
            if matches!(command, "TICK" | "WAIT" | "SHOW") {
                assert!(at_ms >= last);
                last = at_ms;
            }
            if command == "SHOW" {
                assert_eq!(shows.next().unwrap().at_ms, at_ms);
            } else if command.starts_with("ANT_PAGE ") {
                assert_eq!(pages.next().unwrap(), command);
            }
        }
        assert!(shows.next().is_none() && pages.next().is_none());
        assert_eq!(coverage.inputs["ANT_PAGE"], packets.len());
        assert_eq!(last, coverage.duration_ms);
        let states: Vec<_> = run
            .checks
            .iter()
            .filter_map(|c| Some((c.at_ms, c.ride.as_deref()?)))
            .collect();
        assert_eq!(states, rides);
        assert!(states.contains(&(start, "recording")));
        assert!(states.contains(&(end, "saved")));
        assert!(run.checks.iter().any(|c| {
            c.shown
                .as_deref()
                .is_some_and(|s| s.contains("speed=30.0") || s.contains("speed=45.0"))
        }));
        assert_eq!(
            run.checks.iter().map(|c| c.buttons.len()).sum::<usize>(),
            buttons
        );
    }
}

#[test]
fn receipt_times_ties_and_repeated_reports_survive_identical_pass_times() {
    fn edge(buf: &mut [u8], sequence: u32, input: Input) -> Event<'_> {
        let edge = Edge {
            sequence,
            received_ms: 41,
            input,
        };
        call(buf, 47, "InputSource", "take_edge", edge)
    }
    let button = Input::Button { id: 2, code: 1 };
    let bytes = session([
        Event::Pass { now_ms: 47 },
        edge(&mut [0; 64], 1, button),
        edge(&mut [0; 64], 2, button),
        edge(&mut [0; 64], 3, Input::Touch(Point { x: 239, y: 319 })),
        edge(&mut [0; 64], 4, Input::Cancel),
        edge(&mut [0; 64], 5, Input::Release),
        Event::RideState("recording"),
        Event::Pass { now_ms: 47 },
        Event::RideState("paused"),
        Event::Shown("time=0:00:00 speed=-- power=0"),
    ]);
    let run = translate(&bytes).unwrap();
    assert_eq!(
        run.script,
        "41 BUTTON 2 1\n41 BUTTON 2 1\n41 DOWN 239 319\n41 TOUCH LOSS\n41 UP\n47 TICK\n47 SHOW\n47 TICK\n47 SHOW\n"
    );
    assert_eq!(run.checks[0].buttons, [(2, 1), (2, 1)]);
    assert_eq!(run.checks[1].ride.as_deref(), Some("paused"));
    assert_eq!(
        run.checks[1].shown.as_deref(),
        Some("time=0:00:00 speed=-- power=0")
    );
}

#[test]
fn gps_preserves_quality_and_optional_speed_without_refreshing_an_old_fix() {
    let fix = gps::Snapshot {
        state: FixState::Fresh,
        latitude_e7: Some(-23),
        longitude_e7: Some(34),
        epoch_ms: Some(300),
        age_ms: Some(2),
        satellites: Some(3),
        utc_ms: Some(1_790_000_000_100),
        ..Default::default()
    };
    fn position(buf: &mut [u8], now: u64, gps: gps::Snapshot) -> Event<'_> {
        let snapshot = Some(positioning::Snapshot {
            gps,
            transport: positioning::Transport::Receiving,
            sequence: 1,
            received_at_ms: None,
            fault_at_ms: None,
        });
        call(buf, now, "Positioning", "snapshot", snapshot)
    }
    let updated = gps::Snapshot {
        satellites: Some(5),
        speed_mm_s: Some(0),
        ..fix
    };
    let bytes = session([
        Event::Pass { now_ms: 100 },
        position(&mut [0; 200], 100, fix),
        position(&mut [0; 200], 100, updated),
        position(&mut [0; 200], 100, updated),
        Event::Pass { now_ms: 150 },
        position(
            &mut [0; 200],
            150,
            gps::Snapshot {
                state: FixState::NoFix,
                ..Default::default()
            },
        ),
    ]);
    assert_eq!(
        translate(&bytes).unwrap().script,
        "100 UTC 1790000000100\n98 GPS_FIX -23 34 300 0\n98 GPS_FIX -23 34 300 1 0\n100 TICK\n150 GPS_LOST\n150 TICK\n150 SHOW\n"
    );
}

#[test]
fn the_two_battery_readers_share_one_sample_and_only_real_refreshes_extend_it() {
    let sample = Some(device_api::input::InputSnapshot {
        battery: Observation::Fresh {
            value: (60, 3770),
            received_ms: 80,
        },
        power: Observation::Fresh {
            value: 7,
            received_ms: 70,
        },
        button_counts: [0; 3],
        touch_available: true,
        touch_errors: 0,
        companion_valid: 1,
        companion_bad_crc: 0,
        uart_errors: 0,
        input_lost: 3,
    });
    let battery = |at, mv| Some((60u8, mv, at));
    let light = Observation::Fresh {
        value: sensors::Light(231),
        received_ms: 60,
    };
    let invalid = Some((60u8, 999u16, 110u64));
    let bytes = session([
        Event::Pass { now_ms: 100 },
        call(&mut [0; 80], 100, "InputObservation", "snapshot", sample),
        call(
            &mut [0; 80],
            100,
            "Power",
            "battery",
            battery(80u64, 3770u16),
        ),
        call(&mut [0; 80], 100, "Sensors", "light", light),
        Event::Pass { now_ms: 110 },
        call(&mut [0; 80], 110, "Power", "battery", battery(101, 3770)),
        call(&mut [0; 80], 110, "Power", "battery", invalid),
    ]);
    let run = translate(&bytes).unwrap();
    assert_eq!(
        run.script,
        "80 BATTERY 60 3770\n70 POWER_STATUS 7\n60 AMBIENT 231\n100 TICK\n101 BATTERY 60 3770\n110 TICK\n110 SHOW\n"
    );
    assert_eq!(run.coverage.input_lost, 3);
    assert_eq!(run.coverage.unsupported["invalid battery"], 1);
}

#[test]
fn coverage_counts_gaps_without_copying_private_text() {
    let bytes = session([
        Event::Pass { now_ms: 10 },
        Event::Command("WIFI CONFIG private"),
        Event::Synthetic(Input::Button { id: 1, code: 1 }),
        Event::Lost {
            blocks: 2,
            bytes: 42,
        },
        Event::TooLarge {
            capability: 1,
            operation: 2,
        },
        Event::RideState("private"),
        Event::Shown("power=private"),
        Event::Pass { now_ms: 20 },
        Event::RideState("ready"),
    ]);
    let run = translate(&bytes).unwrap();
    assert_eq!(run.script, "10 TICK\n20 TICK\n20 SHOW\n");
    assert_eq!(run.coverage.lost_blocks, 2);
    assert_eq!(run.coverage.lost_bytes, 42);
    assert_eq!(run.coverage.unsupported.len(), 4);
    assert_eq!(run.coverage.oversized_records, 1);
    assert!(
        !serde_json::to_string(&(run.checks, run.coverage))
            .unwrap()
            .contains("private")
    );
}

#[test]
fn after_a_lost_block_resume_on_the_recorded_clock_and_flag_late_inputs() {
    let mut bytes = session([Event::Pass { now_ms: 20 }, Event::RideState("ready")]);
    let mut block = trace::Encoder::new([0; 512]);
    block.push(&Event::Pass { now_ms: 400 }).unwrap();
    block.restart();
    block
        .push(&Event::Lost {
            blocks: 1,
            bytes: 42,
        })
        .unwrap();
    let button = |received_ms| Edge {
        sequence: 1,
        received_ms,
        input: Input::Button { id: 2, code: 1 },
    };
    for at in [10, 390] {
        block
            .push(&call(
                &mut [0; 64],
                400,
                "InputSource",
                "take_edge",
                button(at),
            ))
            .unwrap();
    }
    bytes.extend_from_slice(block.sealed());
    let run = translate(&bytes).unwrap();
    assert_eq!(
        run.script,
        "20 TICK\n20 SHOW\n10 BUTTON 2 1\n390 BUTTON 2 1\n400 TICK\n400 SHOW\n"
    );
    assert_eq!(run.coverage.delayed_inputs, 1);
    assert_eq!(run.coverage.lost_blocks, 1);
}

#[test]
fn rejects_broken_framing_body_and_clock() {
    let mut bytes = session([Event::Pass { now_ms: 20 }]);
    bytes.pop();
    assert!(translate(&bytes).is_err());
    assert!(translate(&[]).is_err());
    assert!(translate(&session([])).is_err());
    assert!(
        translate(&session([
            Event::Pass { now_ms: 2 },
            Event::Pass { now_ms: 1 }
        ]))
        .is_err()
    );
    let bad = Event::Call(Call {
        method: named("Ant", "take_packet").unwrap(),
        now_ms: 0,
        body: &[],
    });
    assert!(translate(&session([Event::Pass { now_ms: 0 }, bad])).is_err());
}

#[test]
fn reconnect_and_loss_reset_only_the_affected_profile_before_queued_packets() {
    let identity = ant::Identity {
        device_type: 123,
        device_number: 1,
        transmission_type: 1,
    };
    let packet = ant::Packet {
        identity,
        data: [0; 8],
        received_ms: 100,
        generation: 1,
        loss_count: 0,
    };
    let connected = ant::Snapshot {
        scanning: false,
        link: ant::LinkState::Connected,
        selected: Some(identity),
        generation: 1,
        packets: 0,
        dropped_packets: 0,
        discovery_overflows: 0,
        transport_losses: 0,
        tx_failures: 0,
        age_ms: None,
        stale: false,
    };
    let bytes = session([
        Event::Pass { now_ms: 100 },
        call(&mut [0; 64], 100, "Ant", "channels", (0u8, Some(connected))),
        call(&mut [0; 64], 100, "Ant", "take_packet", packet),
        Event::Pass { now_ms: 200 },
        call(
            &mut [0; 64],
            200,
            "Ant",
            "channels",
            (
                0u8,
                Some(ant::Snapshot {
                    generation: 2,
                    ..connected
                }),
            ),
        ),
        call(
            &mut [0; 64],
            200,
            "Ant",
            "take_packet",
            ant::Packet {
                received_ms: 98,
                generation: 2,
                ..packet
            },
        ),
        call(
            &mut [0; 64],
            200,
            "Ant",
            "take_packet",
            ant::Packet {
                received_ms: 188,
                generation: 2,
                loss_count: 1,
                ..packet
            },
        ),
        call(
            &mut [0; 64],
            200,
            "Ant",
            "channels",
            (0u8, None::<ant::Snapshot>),
        ),
    ]);
    let run = translate(&bytes).unwrap();
    assert_eq!(
        run.script,
        "100 ANT_PAGE 123 0000000000000000\n100 TICK\n200 ANT_LOST 123\n98 ANT_PAGE 123 0000000000000000\n188 ANT_LOST 123\n188 ANT_PAGE 123 0000000000000000\n200 ANT_LOST 123\n200 TICK\n200 SHOW\n"
    );
    assert_eq!(run.coverage.delayed_inputs, 1);
}
