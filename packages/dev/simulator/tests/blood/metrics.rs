use crate::{LapStart, blood_sim, rides};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs};
use vana_domain::ride::{
    load::PowerLoad,
    log::Sample,
    metrics::{Cadence, Odometer},
    power_trace::PowerTrace,
    totals::Totals,
    zones::{TrainingProfile, ZoneTime},
};
use vana_domain::sensors::ant::Crank;
use vana_domain::workout::{
    codec,
    model::{Intensity, Length, Step, Target, Workout},
};

const FRESH_MS: u64 = 3_000;
const ANT_STARTUP: &str = concat!(
    "a50c6ff10410f10100000000960049f6",
    "a50c6ff10410f102000000009600cb2e",
    "a50c6ff10410f1032efb159c9a007f1f",
);

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            env::temp_dir().join(format!("blood-metrics-{tag}-{}-{seq}", std::process::id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy, Default)]
struct Gauge<T> {
    value: Option<T>,
    at: u64,
}

impl<T: Copy> Gauge<T> {
    fn set(&mut self, at: u64, value: T) {
        self.value = Some(value);
        self.at = at;
    }

    fn clear(&mut self) {
        self.value = None;
    }

    fn at(&self, now: u64) -> Option<T> {
        (now.saturating_sub(self.at) < FRESH_MS)
            .then_some(self.value)
            .flatten()
    }
}

#[derive(Clone, Copy, Default)]
struct Readings {
    speed: Option<u32>,
    power: Option<u16>,
    heart: Option<u16>,
    cadence_rpm: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Home,
    Recording,
    Paused,
    AutoPaused,
    Done,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Recording => "recording",
            Self::Paused => "paused",
            Self::AutoPaused => "auto_paused",
            Self::Done => "done",
        }
    }
}

struct ExpectedRow {
    at_ms: u64,
    phase: &'static str,
    ftp_watts: u16,
    lthr_bpm: u16,
    metrics: Value,
    power_bars: Value,
}

struct Harness {
    trace: String,
    now_ms: u64,
    phase: Phase,
    active_ms: u64,
    counted_ms: u64,
    profile: TrainingProfile,
    odo: Odometer,
    totals: Totals,
    load: PowerLoad,
    zones: ZoneTime,
    power_trace: PowerTrace,
    speed: Gauge<u32>,
    power: Gauge<u16>,
    heart: Gauge<u16>,
    cadence_rpm: Gauge<u16>,
    ant_cadence: Cadence,
    expected: Vec<ExpectedRow>,
}

impl Harness {
    fn new() -> Self {
        Self {
            trace: String::new(),
            now_ms: 0,
            phase: Phase::Home,
            active_ms: 0,
            counted_ms: 0,
            profile: TrainingProfile::DEFAULT,
            odo: Odometer::new(),
            totals: Totals::new(),
            load: PowerLoad::new(),
            zones: ZoneTime::new(),
            power_trace: PowerTrace::new(),
            speed: Gauge::default(),
            power: Gauge::default(),
            heart: Gauge::default(),
            cadence_rpm: Gauge::default(),
            ant_cadence: Cadence::new(),
            expected: Vec::new(),
        }
    }

    fn line(&mut self, at_ms: u64, command: &str) {
        assert!(at_ms >= self.now_ms, "trace time went backwards");
        self.advance_to(at_ms, false);
        writeln!(self.trace, "{at_ms} {command}").unwrap();
        self.now_ms = at_ms;
    }

    fn set_profile(&mut self, at_ms: u64, ftp: u16, lthr: u16) {
        self.profile = TrainingProfile::new(ftp, lthr).unwrap();
        self.line(at_ms, &format!("PROFILE {ftp} {lthr}"));
    }

    fn inject(&mut self, at_ms: u64, readings: Readings) {
        assert!(at_ms >= self.now_ms, "inject time went backwards");
        self.advance_to(at_ms, false);
        if let Some(speed) = readings.speed {
            self.speed.set(at_ms, speed);
            writeln!(self.trace, "{at_ms} WHEEL {speed}").unwrap();
        }
        if let Some(watts) = readings.power {
            self.power.set(at_ms, watts);
            writeln!(self.trace, "{at_ms} POWER {watts}").unwrap();
        }
        if let Some(bpm) = readings.heart {
            self.heart.set(at_ms, bpm);
            writeln!(self.trace, "{at_ms} HR {bpm}").unwrap();
        }
        if let Some(rpm) = readings.cadence_rpm {
            self.cadence_rpm.set(at_ms, rpm);
            writeln!(self.trace, "{at_ms} CADENCE {rpm}").unwrap();
        }
        self.now_ms = at_ms;
    }

    fn lost_speed(&mut self, at_ms: u64) {
        self.speed.clear();
        self.line(at_ms, "LOST");
    }

    fn connect_ant_cadence(&mut self, start_ms: u64) {
        self.line(start_ms, &format!("RX {ANT_STARTUP}"));
        self.line(start_ms + 2900, &format!("RX {ANT_STARTUP}"));
        self.line(start_ms + 2910, "ANT CONNECT CADENCE");
        self.rx_frame(start_ms + 2911, 1, [0x17, 122, 0x34, 0, 5, 3, 0, 0]);
    }

    fn rx_crank(&mut self, at_ms: u64, ticks: u16, count: u16) {
        let [a, b] = ticks.to_le_bytes();
        let [c, d] = count.to_le_bytes();
        let data = [0, 0, 0, 0, a, b, c, d];
        self.rx_frame(at_ms, 122, data);
        self.ant_cadence
            .receive(Crank::decode(122, data).unwrap(), at_ms);
    }

    fn rx_frame(&mut self, at_ms: u64, group: u8, payload: [u8; 8]) {
        assert!(at_ms >= self.now_ms, "RX time went backwards");
        self.advance_to(at_ms, false);
        write!(self.trace, "{at_ms} RX ").unwrap();
        let mut crc = 0u16;
        for byte in [0xa5, 12, 0x6f, 0xf1, 4, group].into_iter().chain(payload) {
            write!(self.trace, "{byte:02x}").unwrap();
            crc ^= u16::from(byte) << 8;
            for _ in 0..8 {
                crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
            }
        }
        writeln!(self.trace, "{:04x}", crc.swap_bytes()).unwrap();
        self.now_ms = at_ms;
    }

    fn start(&mut self, at_ms: u64) {
        assert_eq!(self.phase, Phase::Home);
        assert!(at_ms >= self.now_ms);
        self.advance_to(at_ms, false);
        writeln!(self.trace, "{at_ms} ACT").unwrap();
        self.active_ms = 0;
        self.counted_ms = 0;
        self.totals = Totals::new();
        self.load = PowerLoad::new();
        self.zones = ZoneTime::new();
        self.power_trace = PowerTrace::new();
        self.phase = Phase::Recording;
        self.now_ms = at_ms;
    }

    fn pause(&mut self, at_ms: u64) {
        assert_eq!(self.phase, Phase::Recording);
        assert_eq!(at_ms % 1000, 0, "pauses align to whole seconds");
        self.advance_to(at_ms, true);
        writeln!(self.trace, "{at_ms} ACT").unwrap();
        self.phase = Phase::Paused;
        self.now_ms = at_ms;
    }

    fn resume(&mut self, at_ms: u64) {
        assert_eq!(self.phase, Phase::Paused);
        assert_eq!(at_ms % 1000, 0, "resumes align to whole seconds");
        self.advance_to(at_ms, true);
        writeln!(self.trace, "{at_ms} ACT").unwrap();
        self.phase = Phase::Recording;
        self.now_ms = at_ms;
    }

    fn finish(&mut self, pause_at_ms: u64) {
        self.pause(pause_at_ms);
        self.line(pause_at_ms + 100, "BACK");
        self.line(pause_at_ms + 200, "ACT");
        self.phase = Phase::Done;
    }

    fn dismiss_done(&mut self, at_ms: u64) {
        assert_eq!(self.phase, Phase::Done);
        self.line(at_ms, "ACT");
        self.phase = Phase::Home;
    }

    fn auto_pause_at(&mut self, at_ms: u64) {
        assert_eq!(self.phase, Phase::Recording);
        assert_eq!(at_ms % 1000, 0);
        self.advance_to(at_ms, true);
        self.phase = Phase::AutoPaused;
    }

    fn auto_resume_at(&mut self, at_ms: u64) {
        assert_eq!(self.phase, Phase::AutoPaused);
        assert_eq!(at_ms % 1000, 0);
        self.advance_to(at_ms, true);
        self.phase = Phase::Recording;
    }

    fn show(&mut self, at_ms: u64) {
        assert!(at_ms >= self.now_ms);
        self.advance_to(at_ms, true);
        writeln!(self.trace, "{at_ms} SHOW").unwrap();
        self.now_ms = at_ms;
        self.expected.push(ExpectedRow {
            at_ms,
            phase: self.phase.name(),
            ftp_watts: self.profile.ftp_watts,
            lthr_bpm: self.profile.lthr_bpm,
            metrics: self.expected_metrics(),
            power_bars: self.expected_power_bars(),
        });
    }

    /// Advance 1-second odometer boundaries strictly before `target_ms`, or
    /// through `target_ms` when `inclusive` is true.
    fn advance_to(&mut self, target_ms: u64, inclusive: bool) {
        loop {
            let due = self.odo.due_ms();
            if due > target_ms || (!inclusive && due == target_ms) {
                break;
            }
            if self.phase == Phase::Recording {
                self.active_ms += due - self.now_ms;
            }
            self.now_ms = due;
            let sample = self.sample_at(due);
            let step = self.odo.step(due, sample.speed_mm_s).unwrap();
            if self.phase == Phase::Recording {
                let ms = self
                    .active_ms
                    .saturating_sub(self.counted_ms)
                    .min(step.elapsed_ms);
                self.counted_ms = self.active_ms;
                if ms > 0 {
                    let mm = step.distance_mm * ms / step.elapsed_ms;
                    self.totals.add(ms, mm, &sample, None);
                    if let Some(watts) = sample.power_watts {
                        self.load.add(ms, watts);
                    }
                    self.zones.add(ms, &sample, &self.profile);
                    self.power_trace.add(ms, sample.power_watts);
                }
            }
        }
        if self.phase == Phase::Recording && target_ms > self.now_ms {
            self.active_ms += target_ms - self.now_ms;
        }
    }

    fn sample_at(&self, now: u64) -> Sample {
        let cadence_tenths = self
            .ant_cadence
            .tenths(now)
            .or_else(|| self.cadence_rpm.at(now).map(|rpm| rpm.saturating_mul(10)));
        Sample {
            speed_mm_s: self.speed.at(now),
            power_watts: self.power.at(now),
            heart_bpm: self.heart.at(now),
            cadence_tenths,
            ..Sample::default()
        }
    }

    fn expected_metrics(&self) -> Value {
        assert_eq!(
            self.load.power_ms(),
            self.zones.power_ms.iter().sum::<u64>()
        );
        assert_eq!(self.load.normalized_power(), self.totals.normalized_power());
        assert_eq!(
            self.load.stress_score(self.profile.ftp_watts),
            self.totals.stress_score(self.profile.ftp_watts),
        );
        json!({
            "moving_ms": self.totals.moving_ms(),
            "avg_speed_mm_s": self.totals.avg_speed_mm_s(),
            "max_speed_mm_s": self.totals.max_speed_mm_s(),
            "power_ms": self.load.power_ms(),
            "avg_power": self.totals.avg_power(),
            "max_power": self.totals.max_power(),
            "normalized_power": self.totals.normalized_power(),
            "intensity_hundredths": self.totals.intensity_hundredths(self.profile.ftp_watts),
            "stress_score": self.totals.stress_score(self.profile.ftp_watts),
            "work_kj": self.totals.work_kj(),
            "avg_heart_bpm": self.totals.avg_heart_bpm(),
            "max_heart_bpm": self.totals.max_heart_bpm(),
            "avg_cadence_rpm": self.totals.avg_cadence_rpm(),
            "zones": {
                "power_ms": self.zones.power_ms,
                "heart_ms": self.zones.heart_ms,
            },
        })
    }

    fn expected_power_bars(&self) -> Value {
        let bars: Vec<u16> = if self.power_trace.powered() {
            self.power_trace.bars().to_vec()
        } else {
            Vec::new()
        };
        json!(bars)
    }

    fn run_and_compare(
        &self,
        dir: &TempDir,
        extra_args: &[&str],
        save_path: Option<&Path>,
    ) -> (Vec<Value>, Option<Vec<rides::Ride>>) {
        let trace_path = dir.join("metrics.trace");
        fs::write(&trace_path, &self.trace).unwrap();
        let mut command = Command::new(blood_sim());
        command.arg(&trace_path).args(extra_args);
        if let Some(save) = save_path {
            command.arg("--save").arg(save);
        }
        let output = command.output().expect("run BLOOD_SIM");
        assert!(
            output.status.success(),
            "BLOOD_SIM failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let rows: Vec<Value> = stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), self.expected.len(), "SHOW row count mismatch");
        for (actual, expected) in rows.iter().zip(&self.expected) {
            let at = expected.at_ms;
            let phase = expected.phase;
            assert_eq!(actual["at_ms"], json!(at), "at_ms mismatch at {at} ms");
            assert_eq!(actual["phase"], json!(phase), "phase mismatch at {at} ms");
            assert_eq!(
                actual["options"]["ftp_watts"],
                json!(expected.ftp_watts),
                "ftp_watts at {at} ms"
            );
            assert_eq!(
                actual["options"]["lthr_bpm"],
                json!(expected.lthr_bpm),
                "lthr_bpm at {at} ms"
            );
            assert_eq!(
                actual.get("metrics"),
                Some(&expected.metrics),
                "metrics mismatch at {at} ms ({phase})"
            );
            assert_eq!(
                actual.get("power_bars"),
                Some(&expected.power_bars),
                "power_bars mismatch at {at} ms ({phase})"
            );
        }
        let saved = save_path.map(|path| rides::read(&fs::read(path).unwrap()));
        (rows, saved)
    }
}

fn build_idle_zero_missing_dropout_pause_and_reset() -> Harness {
    let mut h = Harness::new();
    h.line(0, "DIM 0");
    h.line(0, "OPTION AUTO_PAUSE OFF");
    // Idle at boot and while sensor chatter arrives on Home.
    h.show(100);
    h.inject(
        980,
        Readings {
            speed: Some(9000),
            power: Some(350),
            heart: Some(175),
            cadence_rpm: Some(95),
        },
    );
    h.show(2020);

    // Connect ANT+ cadence so Ride 1 exercises fractional cadence_tenths.
    h.connect_ant_cadence(2100);
    // Prime first crank revolution before Ride 1 starts; gauges from 980 ms expire by 4000 ms.
    h.rx_crank(5100, 1000, 10);

    // Ride 1: non-whole start (5400 ms) -> first step is 600 ms; missing power,
    // speed threshold (499 vs 500), fractional ANT+ cadence + coasting zero, non-whole finish.
    h.start(5400);
    // 1 revolution in 711 ticks = 600 * 1024 / 711 = 864.1 -> 864 tenths (86.4 rpm).
    h.rx_crank(5980, 1711, 11);
    h.inject(
        5980,
        Readings {
            speed: Some(499),
            heart: Some(148),
            ..Default::default()
        },
    );
    h.show(6020);

    // 1 revolution in 710 ticks = 600 * 1024 / 710 = 865.3 -> 865 tenths (86.5 rpm).
    h.rx_crank(6980, 2421, 12);
    h.inject(
        6980,
        Readings {
            speed: Some(500),
            heart: Some(150),
            ..Default::default()
        },
    );
    h.show(7020);

    // Coasting (same crank count) + moving at 8333 mm/s.
    for sec in 8..=11 {
        let t = sec * 1000 - 20;
        if sec <= 9 {
            h.rx_crank(t, 2421 + (sec - 7) as u16 * 683, 12 + (sec - 7) as u16);
        } else {
            h.rx_crank(t, 2421 + 2 * 683, 14);
        }
        h.inject(
            t,
            Readings {
                speed: Some(8333),
                heart: Some(170),
                ..Default::default()
            },
        );
    }
    h.finish(11_000);
    h.show(11_300);

    // Ride 2: reset clears Ride 1; explicit zero power vs missing; dropout; manual pause + chatter.
    h.dismiss_done(12_000);
    h.start(15_000);
    h.show(15_020);

    // 6 s of explicit zeros: zero power counts as powered with [0, 0] bars; zero cadence ignored.
    for sec in 16..=21 {
        h.inject(
            sec * 1000 - 20,
            Readings {
                speed: Some(0),
                power: Some(0),
                heart: Some(120),
                cadence_rpm: Some(0),
            },
        );
    }
    h.show(21_020);

    // 5 s powered riding.
    for sec in 22..=26 {
        h.inject(
            sec * 1000 - 20,
            Readings {
                speed: Some(7500),
                power: Some(220),
                heart: Some(160),
                cadence_rpm: Some(88),
            },
        );
    }
    h.show(26_020);

    // Immediate speed loss + 6 s sensor dropout (27..=32): power/HR/cadence from 25980 expire at 29000.
    h.lost_speed(26_980);
    h.show(32_020);

    // Sensors return at 32980, then whole-second manual pause at 33000.
    h.inject(
        32_980,
        Readings {
            speed: Some(9000),
            power: Some(280),
            heart: Some(178),
            cadence_rpm: Some(94),
        },
    );
    h.pause(33_000);
    h.show(33_020);

    // High sensor chatter while paused must not pollute maxima, totals, zones or power bars.
    for sec in 35..=36 {
        h.inject(
            sec * 1000 - 20,
            Readings {
                speed: Some(20_000),
                power: Some(999),
                heart: Some(210),
                cadence_rpm: Some(130),
            },
        );
    }
    h.show(36_020);

    // Resume on whole second; overwrite gauges before 38000 step, ride 3 s, finish.
    h.resume(37_000);
    for sec in 38..=40 {
        h.inject(
            sec * 1000 - 20,
            Readings {
                speed: Some(6000),
                power: Some(180),
                heart: Some(145),
                cadence_rpm: Some(82),
            },
        );
    }
    h.finish(40_000);
    h.show(40_300);

    // Ride 3: reset again with lower maxima, plus auto-pause and auto-resume on whole seconds.
    h.dismiss_done(41_000);
    h.line(41_100, "OPTION AUTO_PAUSE ON");
    h.start(45_000);
    for sec in 46..=48 {
        h.inject(
            sec * 1000 - 20,
            Readings {
                speed: Some(5000),
                power: Some(150),
                heart: Some(130),
                cadence_rpm: Some(75),
            },
        );
    }
    h.show(48_020);

    // Drop wheel speed below 833 mm/s at 49000 -> auto-pauses cleanly at 50000.
    h.inject(
        48_980,
        Readings {
            power: Some(90),
            heart: Some(125),
            cadence_rpm: Some(60),
            ..Default::default()
        },
    );
    h.inject(
        49_000,
        Readings {
            speed: Some(400),
            ..Default::default()
        },
    );
    h.inject(
        49_980,
        Readings {
            power: Some(90),
            heart: Some(125),
            cadence_rpm: Some(60),
            ..Default::default()
        },
    );
    h.auto_pause_at(50_000);
    h.show(50_020);

    // Auto-resume: wheel >= 1250 mm/s at 52000 -> resumes at 53000.
    h.inject(
        52_000,
        Readings {
            speed: Some(4000),
            ..Default::default()
        },
    );
    h.auto_resume_at(53_000);
    h.show(53_020);

    for sec in 54..=55 {
        h.inject(
            sec * 1000 - 20,
            Readings {
                speed: Some(5500),
                power: Some(160),
                heart: Some(135),
                cadence_rpm: Some(80),
            },
        );
    }
    h.finish(55_000);
    h.show(55_300);
    h
}

fn build_normalized_power_profile_and_long_trace() -> Harness {
    let mut h = Harness::new();
    h.line(0, "DIM 0");
    h.line(0, "OPTION AUTO_PAUSE OFF");
    // Non-whole start (400 ms) gives a 600 ms first step and non-whole finish (374600 ms).
    h.start(400);

    for sec in 1..=375 {
        let (speed, watts, bpm, cad) = match sec {
            1..=29 => {
                let high = sec % 2 == 1;
                (
                    8500,
                    if high { 320 } else { 100 },
                    if high { 168 } else { 145 },
                    if high { 95 } else { 82 },
                )
            }
            30 => (8500, 320, 174, 96),
            31..=60 => (9200, 360, 186, 100),
            61..=90 => (6500, 80, 140, 72),
            91..=100 => (7000, 0, 130, 0),
            101..=180 => {
                let zone_watts = [120, 170, 210, 250, 290, 340, 410][(sec / 10) % 7];
                let zone_hr = [132, 148, 158, 166, 176][(sec / 12) % 5];
                (8000 + (sec as u32 % 5) * 400, zone_watts, zone_hr, 90)
            }
            181..=270 => (7800, 240, 162, 88),
            _ => (8800, 310, 172, 92),
        };
        h.inject(
            sec as u64 * 1000 - 20,
            Readings {
                speed: Some(speed),
                power: Some(watts),
                heart: Some(bpm),
                cadence_rpm: Some(cad),
            },
        );
        match sec {
            29 => h.show(29_020),
            30 => h.show(30_020),
            90 => {
                h.show(90_020);
                // Mid-ride profile edit updates IF/TSS immediately without moving past zone time.
                h.set_profile(90_040, 260, 170);
                h.show(90_060);
            }
            180 => h.show(180_020),
            185 => h.show(185_020),
            365 => h.show(365_020),
            _ => {}
        }
    }
    h.finish(375_000);
    h.show(375_300);
    h
}

fn build_workout_and_alarms() -> (Harness, Vec<u8>) {
    let workout = Workout::new(
        "METRICS MIX",
        &[
            Step::new(Intensity::Warmup, Length::Time(6), Target::Free),
            Step::new(
                Intensity::Work,
                Length::Distance(100),
                Target::Watts {
                    low: 200,
                    high: 260,
                },
            ),
            Step::new(Intensity::Cooldown, Length::Time(6), Target::Free),
        ],
        &[],
        None,
    );
    let plan_bytes = codec::encode(&workout);

    let mut h = Harness::new();
    h.line(0, "OPTION AUTO_PAUSE OFF");
    h.line(0, "OPTION HR_HIGH 160");
    h.line(0, "OPTION POWER_HIGH 280");
    h.line(0, "UTC 1700000000000");
    h.start(0);

    // 14 s riding: completes 6 s warmup (Step lap) + 50 m work (DistanceStep lap) + triggers HR_HIGH / POWER_HIGH alarms after 10 s hold.
    for sec in 1..=14 {
        let (speed, watts, bpm, cad) = if sec <= 6 {
            (8000, 210, 166, 88)
        } else if sec <= 12 {
            (20_000, 315, 170, 95)
        } else {
            (6000, 150, 152, 80)
        };
        h.inject(
            sec * 1000 - 20,
            Readings {
                speed: Some(speed),
                power: Some(watts),
                heart: Some(bpm),
                cadence_rpm: Some(cad),
            },
        );
        if matches!(sec, 7 | 11 | 12 | 14) {
            h.show(sec * 1000 + 20);
        }
    }
    h.finish(15_000);
    h.show(15_300);
    (h, plan_bytes.to_vec())
}

fn build_distance_and_manual_laps() -> Harness {
    let mut h = Harness::new();
    h.line(0, "OPTION AUTO_PAUSE OFF");
    h.line(0, "OPTION AUTO_LAP 1");
    h.line(0, "UTC 1700000000000");
    h.start(0);

    // 26 s at 50000 mm/s crosses 1 km at 21 s (Distance lap), plus a manual lap at 24500 ms.
    for sec in 1..=26 {
        if sec == 25 {
            h.line(24_500, "BACK");
        }
        h.inject(
            sec * 1000 - 20,
            Readings {
                speed: Some(50_000),
                power: Some(240 + (sec as u16 % 3) * 20),
                heart: Some(158),
                cadence_rpm: Some(92),
            },
        );
        if matches!(sec, 19 | 21 | 25) {
            h.show(sec * 1000 + 20);
        }
    }
    h.finish(26_000);
    h.show(26_300);
    h
}

#[test]
fn rust_metrics_reference_model() {
    let mixed = build_idle_zero_missing_dropout_pause_and_reset();
    // Idle rows have empty metrics and no power bars.
    assert_eq!(mixed.expected[0].metrics["moving_ms"], json!(0));
    assert_eq!(mixed.expected[0].power_bars, json!([]));
    assert_eq!(mixed.expected[1].metrics["moving_ms"], json!(0));
    assert_eq!(mixed.expected[1].power_bars, json!([]));
    // Ride 1: 499 mm/s does not move, missing power keeps power_bars empty, non-whole active time.
    assert_eq!(mixed.expected[2].metrics["moving_ms"], json!(0));
    assert_eq!(mixed.expected[2].metrics["max_speed_mm_s"], json!(499));
    assert_eq!(mixed.expected[2].metrics["avg_speed_mm_s"], Value::Null);
    assert_eq!(mixed.expected[2].power_bars, json!([]));
    assert_eq!(mixed.expected[3].metrics["moving_ms"], json!(1000));
    assert_eq!(mixed.expected[4].power_bars, json!([]));
    assert_eq!(mixed.expected[4].metrics["avg_power"], Value::Null);
    // Ride 2 reset + explicit POWER 0 produces nonempty zero power bars and 0 avg/work.
    assert_eq!(mixed.expected[5].metrics["moving_ms"], json!(0));
    assert_eq!(mixed.expected[5].metrics["max_speed_mm_s"], Value::Null);
    assert_eq!(mixed.expected[6].metrics["power_ms"], json!(6000));
    assert_eq!(mixed.expected[6].metrics["avg_power"], json!(0));
    assert_eq!(mixed.expected[6].metrics["work_kj"], json!(0));
    assert_eq!(mixed.expected[6].metrics["avg_cadence_rpm"], Value::Null);
    assert_eq!(mixed.expected[6].power_bars, json!([0, 0]));
    // Paused chatter did not change maxima.
    assert_eq!(mixed.expected[9].metrics, mixed.expected[10].metrics);
    assert_eq!(mixed.expected[9].power_bars, mixed.expected[10].power_bars);
    // Ride 3 reset dropped Ride 2's 280 W max power.
    assert_eq!(mixed.expected[12].metrics["max_power"], json!(150));

    let long = build_normalized_power_profile_and_long_trace();
    assert_eq!(long.expected[0].metrics["normalized_power"], Value::Null);
    assert!(long.expected[1].metrics["normalized_power"].is_u64());
    let np_before = long.expected[2].metrics["normalized_power"]
        .as_u64()
        .unwrap();
    let avg_before = long.expected[2].metrics["avg_power"].as_u64().unwrap();
    assert!(np_before > avg_before, "surged NP should exceed avg power");
    // Profile edit changes intensity/stress immediately while leaving past zones unchanged.
    assert_eq!(
        long.expected[2].metrics["zones"],
        long.expected[3].metrics["zones"]
    );
    assert_ne!(
        long.expected[2].metrics["intensity_hundredths"],
        long.expected[3].metrics["intensity_hundredths"]
    );
    assert_ne!(
        long.expected[2].metrics["stress_score"],
        long.expected[3].metrics["stress_score"]
    );
    // Past 36 buckets and double halving produces 18 non-empty bars.
    assert_eq!(
        long.expected
            .last()
            .unwrap()
            .power_bars
            .as_array()
            .unwrap()
            .len(),
        18
    );
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn idle_zero_missing_dropout_pause_and_reset() {
    let dir = TempDir::new("mixed");
    let h = build_idle_zero_missing_dropout_pause_and_reset();
    let (rows, _) = h.run_and_compare(&dir, &[], None);
    assert!(rows.iter().any(|r| r["phase"] == "auto_paused"));
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn normalized_power_profile_edit_and_long_power_trace() {
    let dir = TempDir::new("long");
    let h = build_normalized_power_profile_and_long_trace();
    let (rows, _) = h.run_and_compare(&dir, &[], None);
    assert_eq!(
        rows.last().unwrap()["power_bars"].as_array().unwrap().len(),
        18
    );
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn workout_laps_and_alarms() {
    let dir = TempDir::new("workout");
    let (workout_h, plan_bytes) = build_workout_and_alarms();
    let plan_path = dir.join("plan.vw");
    fs::write(&plan_path, plan_bytes).unwrap();
    let workout_save = dir.join("workout.bin");
    let (rows, saved) = workout_h.run_and_compare(
        &dir,
        &["--workout", plan_path.to_str().unwrap()],
        Some(&workout_save),
    );
    assert!(
        rows.iter().any(|r| !r["alert"].is_null()),
        "expected an alarm to fire during workout ride"
    );
    let rides = saved.unwrap();
    let laps: Vec<LapStart> = rides
        .last()
        .unwrap()
        .samples()
        .filter_map(|s| s.lap)
        .collect();
    assert!(laps.contains(&LapStart::Ride), "laps: {laps:?}");
    assert!(laps.contains(&LapStart::Step), "laps: {laps:?}");
    assert!(laps.contains(&LapStart::DistanceStep), "laps: {laps:?}");

    let laps_h = build_distance_and_manual_laps();
    let laps_save = dir.join("laps.bin");
    let (_, saved) = laps_h.run_and_compare(&dir, &[], Some(&laps_save));
    let rides = saved.unwrap();
    let laps: Vec<LapStart> = rides
        .last()
        .unwrap()
        .samples()
        .filter_map(|s| s.lap)
        .collect();
    assert_eq!(laps, [LapStart::Ride, LapStart::Distance, LapStart::Manual]);
}
