use device_api::input::Role;
use serde_json::{Value, json};
use shell_simulator::ant::device_type::{HEART_RATE, POWER};
use shell_simulator::trace::timeline::field;
use shell_simulator::{models, rides, sim::Sim};
use std::process::Command;
use std::{env, fs};
use vana_domain::ride::log::{Kind, LapStart, SLOT_SIZE};

mod blood {
    mod climb;
    mod continuation;
    mod course;
    mod flight;
    mod frames;
    mod gnss;
    mod laps;
    mod metrics;
    mod phone;
    mod replay;
    mod settings;
    mod store_writer;
    mod terrain;
    mod workouts;
}

const TRACE: &str = "../../firmware/blood/scenarios/reference.trace";

fn blood_sim() -> std::ffi::OsString {
    env::var_os("BLOOD_SIM").expect("run packages/firmware/blood/check --reference")
}

fn snapshot(sim: &mut Sim, at: u64) -> Value {
    let (ok, status) = sim.command("RIDE STATUS");
    assert_eq!(ok, "OK");
    let phase = match (sim.vana_page(), field(&status, "state").unwrap()) {
        ("home", "ready") => "home",
        ("ride", state @ ("recording" | "paused")) => state,
        ("end_ride", "paused") => "confirm",
        ("ride_done", "saved") => "done",
        _ => panic!("{at}: {status}"),
    };
    let number = |name| field(&status, name).unwrap().parse::<u64>().unwrap();
    let mut row = json!({
        "at_ms": at, "phase": phase, "active_ms": number("active_ms"), "rides": number("rides")
    });
    if phase == "recording" {
        let screen = sim.screen();
        for (key, label) in [
            ("heart_bpm", "HEART BPM"),
            ("power_w", "PWR 3S W"),
            ("cadence_rpm", "CAD RPM"),
        ] {
            row[key] = match screen.field(label).unwrap().as_str() {
                "--" => Value::Null,
                n => json!(n.parse::<u16>().unwrap()),
            };
        }
    } else {
        row["slots"] = json!(number("slot"));
    }
    row
}

fn reference_ride() -> (Vec<Value>, rides::Ride) {
    let mut sim = Sim::on(models::C606).boot();
    let heart = sim.ant_sensor(HEART_RATE, 1).identity;
    let power = sim.ant_sensor(POWER, 2).identity;
    sim.pair(&["HEART RATE", "POWER METER"]);
    sim.ant_sensor(HEART_RATE, 1).silent = true;
    sim.ant_sensor(POWER, 2).silent = true;
    sim.advance(4000);
    let start = sim.now();
    let mut rows = Vec::new();
    let mut cadence = None;
    for line in fs::read_to_string(TRACE).unwrap().lines() {
        let (at, command) = line.split_once(' ').unwrap();
        let at = at.parse::<u64>().unwrap();
        sim.advance(start + at - sim.now());
        let now = sim.device.clock_ms();
        let mut send = |sensor, page| {
            let ant = &mut sim.device.sim_mut().ant;
            assert!(ant.tick_hearing(now, [(sensor, page)]).is_empty());
        };
        match command.split_once(' ').unwrap_or((command, "")) {
            ("UTC", utc) => {
                let seconds = utc.parse::<u64>().unwrap() / 1000;
                assert_eq!(sim.command(&format!("TIME SET {seconds}")).0, "OK");
            }
            ("ACT", "") => sim.report(Role::Act),
            ("BACK", "") => sim.report(Role::Back),
            ("SHOW", "") => rows.push(snapshot(&mut sim, at)),
            ("HR", bpm) => send(heart, [0, 0, 0, 0, 0, 0, 0, bpm.parse().unwrap()]),
            // One ANT+ power-only page carries both readings.
            ("CADENCE", rpm) => cadence = Some((at, rpm.parse().unwrap())),
            ("POWER", watts) => {
                let (measured, rpm) = cadence.take().unwrap();
                assert_eq!(at, measured);
                let [lo, hi] = watts.parse::<u16>().unwrap().to_le_bytes();
                send(power, [0x10, 1, 0xff, rpm, lo, hi, lo, hi]);
            }
            _ => panic!("{line}"),
        }
        sim.device.close_rest();
    }
    assert!(cadence.is_none());
    let phases: Vec<_> = rows
        .iter()
        .map(|r| json!([r["phase"], r["active_ms"]]))
        .collect();
    assert_eq!(
        json!(phases),
        json!([
            ["home", 0],
            ["recording", 1200],
            ["recording", 2300],
            ["recording", 3200],
            ["recording", 5600],
            ["paused", 5800],
            ["confirm", 5800],
            ["paused", 5800],
            ["recording", 7000],
            ["paused", 7400],
            ["confirm", 7400],
            ["done", 7400]
        ])
    );
    let readings = |r: &Value| json!([r["heart_bpm"], r["power_w"], r["cadence_rpm"]]);
    assert_eq!(readings(&rows[1]), json!([null, null, null]));
    assert_eq!(readings(&rows[2]), json!([147, 215, 87]));
    assert_eq!(readings(&rows[4]), json!([null, null, null]));

    let mut rides = sim.rides();
    assert_eq!(rides.len(), 1, "expected one Rust ride");
    let ride = rides.pop().unwrap();
    use Kind::*;
    assert_eq!(
        ride.kinds(),
        [
            Start, Samples, Samples, Pause, Resume, Samples, Pause, Finish
        ]
    );
    assert_eq!(ride.samples().count(), 8);
    assert_eq!(ride.samples().nth(3).unwrap().lap, Some(LapStart::Manual));
    let laps = ride
        .samples()
        .filter(|s| s.lap == Some(LapStart::Manual))
        .count();
    rows.last_mut().unwrap()["laps"] = json!(laps);
    (rows, ride)
}

#[test]
fn rust_reference_trace() {
    let (rows, _) = reference_ride();
    assert_eq!(rows.len(), 12);
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn compare_blood() {
    let binary = blood_sim();
    let (rows, ride) = reference_ride();
    let dir = env::temp_dir().join(format!("blood-ride-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("ride.bin");
    let output = Command::new(binary)
        .args([TRACE, "--save"])
        .arg(&path)
        .arg("--fit")
        .arg(dir.join("ride.fit"))
        .output();
    let bytes = fs::read(&path);
    let fit = fs::read(dir.join("ride.fit"));
    fs::remove_dir_all(dir).unwrap();
    let output = output.expect("run BLOOD_SIM");
    assert!(output.status.success(), "{}", output.status);
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.lines().count(), rows.len());
    for (line, row) in text.lines().zip(rows) {
        let actual: Value = serde_json::from_str(line).unwrap();
        for (key, expected) in row.as_object().unwrap() {
            let at = &row["at_ms"];
            assert_eq!(actual.get(key), Some(expected), "{key} at {at} ms");
        }
    }

    let bytes = bytes.unwrap();
    assert_eq!(bytes.len(), ride.entries.len() * SLOT_SIZE);
    let rides = rides::read(&bytes);
    let [saved] = rides.as_slice() else {
        panic!("expected one Blood ride")
    };
    assert_eq!(saved.kinds(), ride.kinds());
    for (actual, expected) in saved.entries.iter().zip(&ride.entries) {
        assert_eq!(actual.sequence, expected.sequence);
        assert_eq!(actual.active_ms, expected.active_ms);
    }
    let fields = |s: &vana_domain::ride::log::Sample| {
        (
            s.active_ms,
            s.heart_bpm,
            s.cadence_tenths,
            s.power_watts,
            s.lap,
        )
    };
    let expected: Vec<_> = ride.samples().map(fields).collect();
    assert_eq!(expected.len(), 8);
    assert_eq!(saved.samples().map(fields).collect::<Vec<_>>(), expected);
    let fit = fit.unwrap();
    assert_eq!(fit, saved.fit(&models::C606.product, None).unwrap());
    assert_eq!(fit, ride.fit(&models::C606.product, None).unwrap());
}

fn files_card() -> firmware_services::testing::Media {
    use firmware_services::le::{put_u16, put_u32, put_u64};
    use firmware_services::{files, sealed, testing::Media, volume};

    let mut media = Media::new(192);
    let mut table = [0; 512];
    table[..16].copy_from_slice(volume::MAGIC);
    table[volume::VERSION_AT] = volume::VERSION;
    put_u16(&mut table, 18, 1);
    put_u32(&mut table, 20, 512);
    put_u64(&mut table, 24, 1);
    put_u64(&mut table, 32, media.sectors);
    table[64..72].copy_from_slice(&volume::FILES);
    put_u64(&mut table, 80, 2);
    put_u64(&mut table, 88, media.sectors - 2);
    sealed::seal(&mut table);
    media.written.insert(0, table);
    media.written.insert(1, table);
    let mut sector = [0; 512];
    let mut store = volume::open(&mut media, &volume::FILES, &mut sector).unwrap();
    files::format(&mut store, 1, &mut sector).unwrap();
    media
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn kept_files() {
    use vana_domain::kept;
    use vana_domain::ride::course::turns::{Kind, Side, Turn};
    use vana_domain::ride::course::{Builder, Course, Point, key};
    use vana_domain::workout::model::{Intensity, Length, Step, Target, Workout};
    use vana_domain::workout::{codec, today};

    let mut media = files_card();
    let mut course = Course::empty();
    let mut builder = Builder::new();
    builder.start(&mut course, &mut ());
    for i in 0..256 {
        let p = Point::new(i.min(128) * 900, (i - 128).max(0) * 900).unwrap();
        builder.push(&mut course, p, &mut ());
    }
    builder.finish(&mut course, &mut ());
    assert_eq!(course.points().len(), 256);
    kept::course::save(&mut media, &course).unwrap();
    let mut corner = Turn::default();
    corner.start_mm = 1_279_000;
    corner.end_mm = 1_283_000;
    corner.kind = Some(Kind::Turn(Side::Right));
    corner.cornered = true;
    kept::course::save_turns(&mut media, key(&course), &[corner], false).unwrap();
    let workout = Workout::new(
        "TEST SET",
        &[
            Step::new(Intensity::Warmup, Length::Time(120), Target::Free),
            Step::new(Intensity::Work, Length::Time(60), Target::Free),
        ],
        &[],
        None,
    );
    today::store(&mut media, &codec::encode(&workout)).unwrap();
    kept::course::load(&mut media, &mut course).unwrap();
    let workout = today::read(&mut media).unwrap().unwrap();
    let binary = blood_sim();

    let dir = env::temp_dir().join(format!("blood-files-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let image: Vec<_> = (0..media.sectors).flat_map(|i| media.get(i)).collect();
    fs::write(dir.join("card.img"), &image).unwrap();
    let replay = |trace: &str, flags: &[&str]| {
        fs::write(dir.join("kept.trace"), trace).unwrap();
        let output = Command::new(&binary)
            .arg(dir.join("kept.trace"))
            .args(flags)
            .arg("--card")
            .arg(dir.join("card.img"))
            .arg("--save-card")
            .arg(dir.join("after.img"))
            .output()
            .unwrap();
        let after = fs::read(dir.join("after.img")).unwrap();
        assert!(after == image, "loading a file changed the card");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect::<Vec<Value>>()
    };
    let frames = replay(
        "0 COURSE LOAD\n0 SHOW\n1 WORKOUT LOAD\n1 SHOW\n2 ACT\n3 SHOW\n",
        &[],
    );
    let boot = replay(
        "0 SHOW\n1 ACT\n2 SHOW\n10 MOVE\n20 MOVE\n30 SHOW\n40 MOVE\n40 SHOW\n",
        &["--ride"],
    );
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(boot[0]["medium"], "ram");
    assert_eq!(boot[0]["page"], "main");
    assert_eq!(boot[1]["page"], "workout");
    assert_eq!(boot[1]["workout_name"], workout.name.as_str());
    assert_eq!(boot[2]["page"], "climb");
    assert_eq!(boot[3]["page"], "map");
    assert_eq!(boot[3]["course_total_m"], frames[0]["course_total_m"]);
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["page"], "main");
    let turns = serde_json::json!({"source":"Stored","count":1,"complete":true});
    assert_eq!(frames[0]["turns"], turns);
    assert_eq!(boot[0]["turns"], turns);
    let distance = frames[0]["course_total_m"].as_u64().unwrap();
    assert!(distance.abs_diff(u64::from(course.length_m())) <= 1);
    assert_eq!(frames[1]["page"], boot[0]["page"]);
    assert_eq!(frames[2]["page"], boot[1]["page"]);
    assert_eq!(frames[2]["workout_name"], workout.name.as_str());
    assert_eq!(frames[1]["workout_steps"], workout.played_len());
    assert_eq!(frames[1]["workout_name"], workout.name.as_str());
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn ant_cadence_in_recorded_samples() {
    use std::fmt::Write as _;
    use vana_domain::{ride::metrics::Cadence, sensors::ant::Crank};

    let binary = blood_sim();

    let startup = concat!(
        "a50c6ff10410f10100000000960049f6",
        "a50c6ff10410f102000000009600cb2e",
        "a50c6ff10410f1032efb159c9a007f1f"
    );
    let mut trace = format!("100 RX {startup}\n3000 RX {startup}\n3010 ANT CONNECT CADENCE\n");
    fn rx(trace: &mut String, at: u64, group: u8, payload: [u8; 8]) {
        write!(trace, "{at} RX ").unwrap();
        let mut crc = 0u16;
        for byte in [0xa5, 12, 0x6f, 0xf1, 4, group].into_iter().chain(payload) {
            write!(trace, "{byte:02x}").unwrap();
            crc ^= u16::from(byte) << 8;
            for _ in 0..8 {
                crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
            }
        }
        writeln!(trace, "{:04x}", crc.swap_bytes()).unwrap();
    }
    rx(&mut trace, 3011, 1, [0x17, 122, 0x34, 0, 5, 3, 0, 0]);

    let mut cadence = Cadence::new();
    let mut expected = Vec::new();
    let wrapped = Some((164, 0));
    let pages: [Option<(u16, u16)>; 11] = [
        Some((64000, 65534)),
        Some((65000, 65535)),
        wrapped,
        None,
        None,
        None,
        wrapped,
        wrapped,
        Some((6308, 1)),
        Some((7058, 2)),
        Some((7058, 2)),
    ];
    for (i, page) in pages.into_iter().enumerate() {
        let active = i as u64 * 1000;
        if let Some((ticks, count)) = page {
            let at = 3900 + active;
            let [a, b] = ticks.to_le_bytes();
            let [c, d] = count.to_le_bytes();
            let data = [0, 0, 0, 0, a, b, c, d];
            rx(&mut trace, at, 122, data);
            cadence.receive(Crank::decode(122, data).unwrap(), at);
        }
        if i == 0 {
            trace.push_str("4000 ACT\n");
        }
        let sample_ms = active.max(10);
        expected.push((sample_ms, cadence.tenths(4000 + sample_ms)));
    }
    trace.push_str("14500 ACT\n14600 MOVE\n14700 ACT\n");

    let dir = env::temp_dir().join(format!("blood-cadence-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("cadence.trace"), trace).unwrap();
    let output = Command::new(binary)
        .arg(dir.join("cadence.trace"))
        .arg("--save")
        .arg(dir.join("ride.bin"))
        .output();
    let bytes = fs::read(dir.join("ride.bin"));
    fs::remove_dir_all(dir).unwrap();
    let output = output.expect("run BLOOD_SIM");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rides = rides::read(&bytes.unwrap());
    let [ride] = rides.as_slice() else {
        panic!("expected one Blood ride")
    };
    let actual: Vec<_> = ride
        .samples()
        .map(|s| (s.active_ms, s.cadence_tenths))
        .collect();
    assert_eq!(actual, expected);
}
