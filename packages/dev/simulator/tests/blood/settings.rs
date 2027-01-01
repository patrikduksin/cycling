use crate::blood_sim;
use device_api::ble_transport::Selection;
use device_api::connectivity::{Text, WifiConfig};
use device_api::server::Bond;
use firmware_shell::preferences::{AppPreferences, Settings, Source};
use firmware_shell::storage::{Settings as _, Store};
use shell_simulator::ant::{AntSensor, device_type::POWER};
use shell_simulator::{devices::Memory, models, session::Session};
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs};
use vana::app::{PreferencesRecord, StoredPreferences, decode_preferences, encode_preferences};
use vana::clock::Zone;
use vana_domain::ride::{alerts, laps::AutoLap, rider::Rider, zones::TrainingProfile};

const EDIT: &str = "\
0 BRIGHTNESS 77
1 IDLE 120 18
2 PROFILE 251 162
3 ZONE UTC-4
4 SOUNDS OFF
5 WHEEL_MM 2123
6 LIGHT ON
7 AUTO OFF
8 SETTINGS SAVE
9 BOOT
10 SHOW
";

fn app(record: &PreferencesRecord) -> AppPreferences {
    AppPreferences::new(&encode_preferences(record)).unwrap()
}

fn defaults() -> Settings {
    Settings {
        app: app(&PreferencesRecord::default()),
        ..Settings::default()
    }
}

fn rider_settings() -> (Settings, Settings) {
    let mut record = PreferencesRecord::default();
    for number in [0x1234, 0x5678] {
        record
            .sensors
            .add(AntSensor::new(POWER, number).identity)
            .unwrap();
    }
    record.options.auto_lap = AutoLap::Every(10);
    record.options.rider = Rider::decode([72, 41, 2]).unwrap();
    record.options.alerts = alerts::Settings {
        power_high_w: 320,
        fuel_every_min: 30,
        radar: false,
        ..Default::default()
    }
    .encode();
    let before = Settings {
        wifi: Some(WifiConfig::new(b"Test network", b"fixture-only", true).unwrap()),
        ble: Some(Selection {
            name: Text::new(b"Test strap").unwrap(),
            address: Some([1, 2, 3, 4, 5, 6]),
            service: 0x180d,
            characteristic: 0x2a37,
        }),
        ble_profile: 1,
        bond: Some(Bond([0x5c; Bond::BYTES])),
        app: app(&record),
        ..Settings::with_values(63, 45, 12, 330).unwrap()
    };

    let mut device = Session::device(models::C606).unwrap();
    device.sdk.set_light(true, 0);
    device.sdk.save_preferences(&mut device.shell, 3000);
    let (day, stored) = decode_preferences(device.shell.settings.app.bytes());
    assert_eq!(stored, StoredPreferences::Current);
    assert_ne!(day.options.theme, record.options.theme);
    record.options.theme = day.options.theme;
    record.profile = TrainingProfile::new(251, 162).unwrap();
    record.options.zone = Zone::utc(-4);
    record.options.sounds = false;
    record.options.wheel.mm = Some(2123);
    record.options.wheel.manual = true;
    record.options.auto_pause = false;
    let after = Settings {
        brightness: 77,
        dim_timeout_secs: 120,
        dim_brightness: 18,
        app: app(&record),
        ..before
    };
    (before, after)
}

fn check_saved(flash: &mut Memory, settings: Settings, sequence: u32) {
    let loaded = Store::new(flash).load().unwrap();
    assert_eq!(loaded.source, Source::Current);
    assert_eq!(loaded.sequence, Some(sequence));
    assert_eq!(
        decode_preferences(loaded.settings.app.bytes()).1,
        StoredPreferences::Current
    );
    if loaded.settings != settings {
        let offset = loaded
            .settings
            .encode()
            .iter()
            .zip(settings.encode())
            .position(|(&a, b)| a != b);
        panic!("settings differ at save {sequence}, first payload byte {offset:?}");
    }
}

#[test]
fn rust_settings_round_trip() {
    let (before, after) = rider_settings();
    let mut flash = Memory::default();
    for (sequence, settings) in [(1, defaults()), (2, before), (3, after)] {
        Store::new(&mut flash).save(settings).unwrap();
        check_saved(&mut flash, settings, sequence);
    }
}

fn replay(dir: &Path, input: Option<&Memory>, trace: &str) -> io::Result<Vec<u8>> {
    let mut command = Command::new(blood_sim());
    command.args(["-", "--ride"]);
    if let Some(input) = input {
        let path = dir.join("input.bin");
        fs::write(&path, input.sectors.as_flattened())?;
        command.arg("--settings").arg(path);
    }
    let path = dir.join("output.bin");
    let mut child = command
        .arg("--save-settings")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let sent = child.stdin.take().unwrap().write_all(trace.as_bytes());
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "BLOOD_SIM exited with {}",
            output.status
        )));
    }
    sent?;
    let rows = String::from_utf8_lossy(&output.stdout);
    for private in ["Test network", "fixture-only", "Test strap"] {
        assert!(
            !rows.contains(private),
            "simulator exposed private settings"
        );
    }
    fs::read(path)
}

fn blood_save(input: Option<&Memory>, trace: &str) -> Memory {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("blood-settings-{}-{nonce}", std::process::id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).unwrap();
    let bytes = replay(&dir, input, trace);
    fs::remove_dir_all(dir).unwrap();
    let mut flash = Memory::default();
    flash
        .sectors
        .as_flattened_mut()
        .copy_from_slice(&bytes.unwrap());
    flash
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn authenticated_phone_survives_independent_settings_edits() {
    // The synthetic record from c606's frozen bond layout, with and without an IRK.
    for has_irk in [false, true] {
        let mut bytes = [0; Bond::BYTES];
        bytes[0] = 1;
        bytes[1..7].copy_from_slice(&[1, 2, 3, 4, 5, 0xc6]);
        bytes[7] = u8::from(has_irk);
        for (byte, value) in bytes[8..40].iter_mut().zip(0u8..) {
            *byte = value;
        }
        if !has_irk {
            bytes[8..24].fill(0);
        }
        bytes[40] = 2;
        let (mut before, mut after) = rider_settings();
        before.bond = Some(Bond(bytes));
        after.bond = before.bond;
        let mut rust = Memory::default();
        Store::new(&mut rust).save(before).unwrap();
        let mut blood = blood_save(Some(&rust), EDIT);
        Store::new(&mut rust).save(after).unwrap();
        check_saved(&mut blood, after, 2);
        assert!(blood.sectors == rust.sectors, "phone settings differ");
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn rider_edits_round_trip_with_rust_roster_and_shell() {
    let (before, _) = rider_settings();
    let (mut record, _) = decode_preferences(before.app.bytes());
    let mut rust = Memory::default();
    Store::new(&mut rust).save(before).unwrap();
    let mut blood = rust.clone();
    for (sequence, edits, rider) in [
        (2, "0 PROFILE AGE 35", [72, 35, 2]),
        (3, "0 PROFILE WEIGHT 80\n0 PROFILE SEX M", [80, 35, 1]),
        (
            4,
            "0 PROFILE SEX -\n0 PROFILE AGE 0\n0 PROFILE WEIGHT 0",
            [0; 3],
        ),
    ] {
        let trace = format!("0 PROFILE\n{edits}\n1 SETTINGS SAVE\n2 BOOT\n3 PROFILE\n");
        blood = blood_save(Some(&blood), &trace);
        record.options.rider = Rider::decode(rider).unwrap();
        let expected = Settings {
            app: app(&record),
            ..before
        };
        Store::new(&mut rust).save(expected).unwrap();
        check_saved(&mut blood, expected, sequence);
        assert!(
            blood.sectors == rust.sectors,
            "rider save {sequence} differs"
        );
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn settings_journal() {
    let (before, after) = rider_settings();
    let mut rust = Memory::default();
    let mut blood = blood_save(None, "0 SETTINGS SAVE\n1 BOOT\n2 SHOW\n");
    Store::new(&mut rust).save(defaults()).unwrap();
    check_saved(&mut blood, defaults(), 1);
    assert!(blood.sectors == rust.sectors, "first save differs");

    Store::new(&mut rust).save(before).unwrap();
    let mut blood = blood_save(Some(&rust), EDIT);
    Store::new(&mut rust).save(after).unwrap();
    check_saved(&mut blood, after, 3);
    assert!(blood.sectors == rust.sectors, "updated journal differs");

    let (mut record, _) = decode_preferences(after.app.bytes());
    let mut limits = alerts::Settings::decode(&record.options.alerts).unwrap();
    limits.heart_high_bpm = 165;
    limits.power_low_w = 124;
    limits.cadence_low_rpm = 64;
    limits.fuel_every_min = 45;
    record.options.auto_lap = AutoLap::Every(1);
    record.options.alerts = limits.encode();
    let changed = Settings {
        app: app(&record),
        ..after
    };
    let trace = "\
0 OPTION HR_HIGH 165
1 OPTION POWER_LOW 124
2 OPTION CADENCE_LOW 64
3 OPTION FUEL 45
3 OPTION AUTO_LAP 1
4 SETTINGS SAVE
";
    let mut blood = blood_save(Some(&blood), trace);
    Store::new(&mut rust).save(changed).unwrap();
    check_saved(&mut blood, changed, 4);
    assert!(blood.sectors == rust.sectors, "alert settings differ");

    let trace = fs::read_to_string("../../firmware/blood/scenarios/pairing.trace").unwrap();
    let mut blood = blood_save(None, &trace);
    let mut rust = Memory::default();
    let mut paired = PreferencesRecord::default();
    let mut meter = AntSensor::new(POWER, 7).identity;
    meter.transmission_type = 2;
    paired.sensors.add(meter).unwrap();
    Store::new(&mut rust)
        .save(Settings {
            app: app(&paired),
            ..defaults()
        })
        .unwrap();
    Store::new(&mut rust).save(defaults()).unwrap();
    check_saved(&mut blood, defaults(), 2);
    assert!(
        blood.sectors == rust.sectors,
        "paired or forgotten meter differs"
    );
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn two_meters_from_one_search_keep_rust_slots_and_preference_order() {
    let trace = include_str!("../../../../firmware/blood/scenarios/pairing.trace");
    let (first, _) = trace.split_once("11500 TICK").unwrap();
    let mut blood = blood_save(None, &format!("{first}9800 ACT\n10200 BACK\n12000 TICK\n"));
    let mut record = PreferencesRecord::default();
    for transmission in [2, 1] {
        let mut meter = AntSensor::new(POWER, 7).identity;
        meter.transmission_type = transmission;
        record.sensors.add(meter).unwrap();
    }
    let settings = Settings {
        app: app(&record),
        ..defaults()
    };
    let mut rust = Memory::default();
    Store::new(&mut rust).save(settings).unwrap();
    check_saved(&mut blood, settings, 1);
    assert!(blood.sectors == rust.sectors, "two-meter settings differ");
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn display_mode_round_trips_with_rust_settings() {
    let mut sim = shell_simulator::sim::Sim::new().boot();
    sim.option("DISPLAY", "SAVER");
    assert!(sim.command("OPTION").1.contains("display=saver"));
    sim.advance(3_000);
    let (saver_record, stored) = decode_preferences(sim.device.shell.settings.app.bytes());
    assert_eq!(stored, StoredPreferences::Current);
    assert_ne!(
        saver_record.options.mode,
        PreferencesRecord::default().options.mode
    );

    let (before, _) = rider_settings();
    let (mut record, _) = decode_preferences(before.app.bytes());
    let mut rust = Memory::default();
    Store::new(&mut rust).save(before).unwrap();
    let mut blood = rust.clone();

    record.options.mode = saver_record.options.mode;
    let with_saver = Settings {
        app: app(&record),
        ..before
    };
    blood = blood_save(
        Some(&blood),
        "0 OPTION DISPLAY SAVER\n1 SETTINGS SAVE\n2 BOOT\n3 SHOW\n",
    );
    Store::new(&mut rust).save(with_saver).unwrap();
    check_saved(&mut blood, with_saver, 2);
    assert!(blood.sectors == rust.sectors, "SAVER settings differ");

    record.options.mode = PreferencesRecord::default().options.mode;
    let with_normal = Settings {
        app: app(&record),
        ..before
    };
    blood = blood_save(
        Some(&blood),
        "0 OPTION DISPLAY NORMAL\n1 SETTINGS SAVE\n2 BOOT\n3 SHOW\n",
    );
    Store::new(&mut rust).save(with_normal).unwrap();
    check_saved(&mut blood, with_normal, 3);
    assert!(blood.sectors == rust.sectors, "NORMAL settings differ");
}
