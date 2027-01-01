use super::super::{blood_sim, files_card};
use firmware_services::testing::Media;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::{env, fs, process::Command};
use vana_domain::ride::{
    log::Sample,
    metrics::Odometer,
    zones::{TrainingProfile, ZoneTime},
};
use vana_domain::workout::{codec, fixtures::FTP_RAMP, history, player::Player, today};

fn ride(card: Option<&Media>, script: &str) -> (Media, Value) {
    let dir = env::temp_dir().join(format!(
        "blood-workouts-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir(&dir).unwrap();
    let mut command = Command::new(blood_sim());
    fs::write(dir.join("workout.trace"), script).unwrap();
    command
        .arg(dir.join("workout.trace"))
        .args(["--ride", "--card"]);
    if let Some(media) = card {
        let image: Vec<_> = (0..media.sectors).flat_map(|i| media.get(i)).collect();
        fs::write(dir.join("before"), image).unwrap();
        command
            .arg(dir.join("before"))
            .args(["--internal", "@blank"]);
    } else {
        command.arg("@training");
    }
    let output = command
        .arg("--save-card")
        .arg(dir.join("after"))
        .output()
        .unwrap();
    let image = fs::read(dir.join("after"));
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let image = image.unwrap();
    let (sectors, tail) = image.as_chunks::<512>();
    assert!(tail.is_empty());
    let mut media = Media::new(sectors.len() as u64);
    for (i, sector) in sectors.iter().enumerate() {
        media.set(i as u64, *sector);
    }
    let text = std::str::from_utf8(&output.stdout).unwrap();
    (
        media,
        serde_json::from_str(text.lines().last().unwrap()).unwrap(),
    )
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn saved_workouts_survive_a_return_to_rust() {
    let (mut media, home) = ride(
        None,
        include_str!("../../../../firmware/blood/scenarios/today.trace"),
    );
    assert_eq!(home["workout_save"], json!({"Saved":{"0":3}}));
    let kept = history::load(&mut media, b'b', 3).unwrap().unwrap();
    assert_eq!(kept.name.as_str(), "TEST SET");
    assert_eq!(kept.started_utc_ms, Some(1_700_000_000_170));
    assert_eq!((kept.summary.steps_done, kept.summary.steps), (1, 3));
    assert!(!kept.summary.finished);
    assert!(history::load(&mut media, b'i', 3).unwrap().is_none());

    let (_, plain) = ride(
        None,
        "0 MOVE\n20 ACT\n100 ACT\n110 MOVE\n120 ACT\n130 SHOW\n",
    );
    assert_eq!(plain["workout_save"], Value::Null);
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn a_ramp_saved_to_internal_flash_keeps_its_own_workout_key() {
    // A card with FILES but no RIDES records to NOR. Its workout key must
    // use that journal, even though the summary itself lives on the card.
    let mut files = files_card();
    today::store(&mut files, &codec::encode(&FTP_RAMP)).unwrap();
    let mut script =
        String::from("0 OPTION AUTO_PAUSE OFF\n0 UTC 1700000000000\n0 ACT\n3000 BACK\n");
    let mut player = Player::new(FTP_RAMP);
    // BACK precedes the odometer update at each boundary. The first
    // power reading arrives just after the tick at 3000.
    player.add(2000, 0, &Sample::new(), &TrainingProfile::default());
    player.skip();
    player.add(1000, 0, &Sample::new(), &TrainingProfile::default());
    for second in 0..60 {
        writeln!(script, "{} POWER 300", 3000 + second * 1000).unwrap();
        player.add(
            1000,
            0,
            &Sample {
                power_watts: Some(300),
                ..Sample::new()
            },
            &TrainingProfile::default(),
        );
    }
    player.skip();
    assert_eq!(player.summary().ftp, Some(225));
    script.push_str("64000 BACK\n64100 ACT\n64200 MOVE\n64300 ACT\n64400 SHOW\n");
    let (mut media, done) = ride(Some(&files), &script);
    assert_eq!(done["workout_save"], json!({"Saved":{"0":1}}));
    assert_eq!(done["estimated_ftp"], 225);
    let kept = history::load(&mut media, b'i', 1).unwrap().unwrap();
    assert_eq!(kept.name, FTP_RAMP.name);
    assert_eq!(kept.summary, player.summary());
    assert_eq!(kept.test, FTP_RAMP.test);
    assert!(history::load(&mut media, b'b', 1).unwrap().is_none());
    assert_eq!(today::read(&mut media).unwrap(), Some(FTP_RAMP));
    assert!(
        media
            .written
            .values()
            .any(|sector| sector.starts_with(&history::encode(&kept)))
    );
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn ramp_uses_the_odometer_reading_even_when_journal_samples_are_half_a_second_later() {
    let mut files = files_card();
    today::store(&mut files, &codec::encode(&FTP_RAMP)).unwrap();
    let mut script = String::from("0 OPTION AUTO_PAUSE OFF\n0 UTC 1700000000000\n");
    let mut odo = Odometer::new();
    let mut player = Player::new(FTP_RAMP);
    let mut zones = ZoneTime::default();
    let profile = TrainingProfile::default();
    let mut sample = Sample::new();
    for now in (0..=64010).step_by(10) {
        if matches!(now % 1000, 490 | 990) {
            let watts = if now % 1000 == 490 { 200 } else { 300 };
            writeln!(script, "{now} POWER {watts}").unwrap();
            sample.power_watts = Some(watts);
        }
        match now {
            500 => script.push_str("500 ACT\n"),
            3500 | 64010 => {
                writeln!(script, "{now} BACK").unwrap();
                player.skip();
            }
            _ => {}
        }
        if let Some(step) = odo.step(now, None) {
            let ms = step.elapsed_ms.min(now - 500);
            player.add(ms, step.distance_mm, &sample, &profile);
            zones.add(ms, &sample, &profile);
        }
    }
    script.push_str("64100 ACT\n64200 MOVE\n64300 ACT\n64400 SHOW\n");
    let (mut media, done) = ride(Some(&files), &script);
    let kept = history::load(&mut media, b'i', 1).unwrap().unwrap();
    assert_eq!(player.summary().ftp, Some(225));
    assert_eq!(done["metrics"]["avg_power"], 300);
    assert_eq!(done["metrics"]["zones"]["power_ms"], json!(zones.power_ms));
    assert_eq!(kept.summary, player.summary());
    assert_eq!(done["estimated_ftp"], 225);
    assert_eq!(done["laps"], 2);
}
