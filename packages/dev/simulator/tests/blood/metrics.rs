use crate::blood_sim;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use vana_domain::ride::{
    log::Sample,
    metrics::{Odometer, Power3s},
    power_trace::PowerTrace,
    rider::Rider,
    totals::Totals,
    zones::{TrainingProfile, ZoneTime},
};

#[derive(Default)]
struct Reference {
    totals: Totals,
    zones: ZoneTime,
    power: PowerTrace,
    profile: TrainingProfile,
    rider: Rider,
}

impl Reference {
    fn add(&mut self, ms: u64, mm: u64, sample: Sample) {
        self.totals.add(ms, mm, &sample, None);
        self.zones.add(ms, &sample, &self.profile);
        self.power.add(ms, sample.power_watts);
    }

    fn row(&self, at: u64, phase: &str) -> Value {
        let t = &self.totals;
        let ftp = self.profile.ftp_watts;
        let bars = if self.power.powered() {
            self.power.bars().to_vec()
        } else {
            Vec::new()
        };
        json!({
            "at_ms": at, "phase": phase, "power_bars": bars,
            "kcal": t.kcal_for(self.rider),
            "avg_watts_per_kg_tenths": t.avg_power().and_then(|w| self.rider.watts_per_kg_tenths(w.into())),
            "metrics": {
                "moving_ms": t.moving_ms(),
                "avg_speed_mm_s": t.avg_speed_mm_s(),
                "max_speed_mm_s": t.max_speed_mm_s(),
                "power_ms": self.zones.power_ms.iter().sum::<u64>(),
                "avg_power": t.avg_power(),
                "max_power": t.max_power(),
                "normalized_power": t.normalized_power(),
                "intensity_hundredths": t.intensity_hundredths(ftp),
                "stress_score": t.stress_score(ftp),
                "work_kj": t.work_kj(),
                "avg_heart_bpm": t.avg_heart_bpm(),
                "max_heart_bpm": t.max_heart_bpm(),
                "avg_cadence_rpm": t.avg_cadence_rpm(),
                "zones": {"power_ms": self.zones.power_ms, "heart_ms": self.zones.heart_ms},
            }
        })
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn rider_edits_revalue_heart_only_and_mixed_power() {
    let mut trace = String::from("0 AUTO OFF\n0 ACT\n");
    let mut ride = Reference::default();
    let mut rows = Vec::new();
    for second in 1..=10 {
        writeln!(trace, "{} HR 140", second * 1000).unwrap();
        ride.add(
            1000,
            0,
            Sample {
                heart_bpm: Some(140),
                ..Sample::new()
            },
        );
    }
    trace.push_str("10000 PROFILE WEIGHT 70\n10000 PROFILE AGE 30\n10000 SHOW\n");
    ride.rider = Rider::decode([70, 30, 0]).unwrap();
    rows.push(ride.row(10000, "recording"));
    trace.push_str("10010 PROFILE SEX M\n10010 SHOW\n");
    ride.rider = Rider::decode([70, 30, 1]).unwrap();
    rows.push(ride.row(10010, "recording"));

    let mut window = Power3s::new();
    for (at, watts) in [(11000, 0), (12000, 215), (13000, 500), (14000, 300)] {
        writeln!(trace, "{at} POWER {watts}\n{at} SHOW").unwrap();
        let sample = Sample {
            power_watts: Some(watts),
            heart_bpm: (at < 13000).then_some(140),
            ..Sample::new()
        };
        ride.add(1000, 0, sample);
        let live = window.update(at, Some(watts)).unwrap();
        let mut row = ride.row(at, "recording");
        row["watts_per_kg_tenths"] = json!(ride.rider.watts_per_kg_tenths(live.into()));
        rows.push(row);
    }
    trace.push_str("14010 PROFILE SEX F\n14010 SHOW\n14020 PROFILE WEIGHT 0\n14020 SHOW\n");
    ride.rider = Rider::decode([70, 30, 2]).unwrap();
    rows.push(ride.row(14010, "recording"));
    ride.rider = Rider::decode([0, 30, 2]).unwrap();
    let mut cleared = ride.row(14020, "recording");
    cleared["watts_per_kg_tenths"] = Value::Null;
    rows.push(cleared);
    check(&trace, &rows);
}

fn check(trace: &str, expected: &[Value]) {
    let mut sim = Command::new(blood_sim())
        .args(["-", "--ride"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    sim.stdin
        .take()
        .unwrap()
        .write_all(trace.as_bytes())
        .unwrap();
    let output = sim.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(text.lines().count(), expected.len());
    for (line, row) in text.lines().zip(expected) {
        let actual: Value = serde_json::from_str(line).unwrap();
        for (key, value) in row.as_object().unwrap() {
            assert_eq!(actual.get(key), Some(value), "{key} at {} ms", row["at_ms"]);
        }
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn missing_zero_dropout_pause_and_rejected_commit() {
    let trace = concat!(
        "0 OPTION AUTO_PAUSE OFF\n400 ACT\n",
        "990 WHEEL 499\n990 HR 120\n1000 SHOW\n",
        "1990 WHEEL 500\n1990 POWER 0\n1990 CADENCE 0\n2000 SHOW\n",
        "2990 WHEEL 8100\n2990 POWER 250\n2990 HR 164\n2990 CADENCE 91\n3000 SHOW\n",
        "3990 LOST\n5000 SHOW\n6000 SHOW\n7000 ACT\n7000 SHOW\n",
        "7990 WHEEL 15000\n7990 POWER 900\n7990 HR 210\n7990 CADENCE 140\n9000 SHOW\n",
        "10000 ACT\n10990 POWER 120\n10990 WHEEL 6100\n10990 CADENCE 68\n10990 HR 145\n",
        "11000 SHOW\n11900 FAIL COMMIT\n12000 ACT\n12000 SHOW\n",
    );
    let mut ride = Reference::default();
    let mut rows = Vec::new();
    // Only 600 ms of the first odometer step belong to the ride.
    let slow = Sample {
        speed_mm_s: Some(499),
        heart_bpm: Some(120),
        ..Sample::new()
    };
    ride.add(600, 299, slow);
    rows.push(ride.row(1000, "recording"));
    let coast = Sample {
        speed_mm_s: Some(500),
        power_watts: Some(0),
        cadence_tenths: Some(0),
        ..slow
    };
    ride.add(1000, 500, coast);
    rows.push(ride.row(2000, "recording"));
    let effort = Sample {
        speed_mm_s: Some(8100),
        power_watts: Some(250),
        heart_bpm: Some(164),
        cadence_tenths: Some(910),
        ..Sample::new()
    };
    ride.add(1000, 8100, effort);
    rows.push(ride.row(3000, "recording"));

    // LOST clears speed immediately. The other readings last through 5 s.
    let no_speed = Sample {
        speed_mm_s: None,
        ..effort
    };
    for _ in 4..=5 {
        ride.add(1000, 0, no_speed);
    }
    rows.push(ride.row(5000, "recording"));
    ride.add(1000, 0, Sample::new());
    rows.push(ride.row(6000, "recording"));
    ride.add(1000, 0, Sample::new());
    rows.push(ride.row(7000, "paused"));
    rows.push(ride.row(9000, "paused"));

    let resumed = Sample {
        speed_mm_s: Some(6100),
        power_watts: Some(120),
        heart_bpm: Some(145),
        cadence_tenths: Some(680),
        ..Sample::new()
    };
    ride.add(1000, 6100, resumed);
    rows.push(ride.row(11000, "recording"));
    let mut rejected = ride.row(12000, "recording");
    rejected["fault"] = json!("MediaError.Write");
    rows.push(rejected);
    check(trace, &rows);
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn normalized_power_profile_edit_and_folded_bars() {
    let mut trace = String::from("0 DIM 0\n0 ACT\n");
    let mut odo = Odometer::new();
    let mut ride = Reference::default();
    let mut rows = Vec::new();
    for second in 1..=375 {
        let now = second * 1000;
        let at = now - 10;
        let watts = [100, 150, 195, 220, 250, 310, 410][(second / 13 % 7) as usize];
        let bpm = [130, 152, 158, 172, 188][(second / 11 % 5) as usize];
        writeln!(trace, "{at} WHEEL 8200\n{at} POWER {watts}\n{at} HR {bpm}").unwrap();
        let sample = Sample {
            speed_mm_s: Some(8200),
            power_watts: Some(watts),
            heart_bpm: Some(bpm),
            ..Sample::new()
        };
        let step = odo.step(now, sample.speed_mm_s).unwrap();
        ride.add(step.elapsed_ms, step.distance_mm, sample);
        if matches!(second, 29 | 30 | 90 | 180 | 185 | 360 | 370 | 375) {
            writeln!(trace, "{now} SHOW").unwrap();
            rows.push(ride.row(now, "recording"));
        }
        if second == 90 {
            // Recompute intensity and stress immediately. Keep earlier zone time.
            trace.push_str("90020 PROFILE 260 170\n90030 SHOW\n");
            ride.profile = TrainingProfile::new(260, 170).unwrap();
            rows.push(ride.row(90030, "recording"));
        }
    }
    trace.push_str(
        "375100 ACT\n375200 BACK\n375300 ACT\n375300 SHOW\n375400 ACT\n375500 ACT\n375500 SHOW\n",
    );
    rows.push(ride.row(375300, "done"));
    rows.push(Reference::default().row(375500, "recording"));
    check(&trace, &rows);
}
