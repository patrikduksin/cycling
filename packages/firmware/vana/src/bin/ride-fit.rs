//! Convert an exported raw ride prefix (`ride-slots.bin`) into FIT activity
//! files with the same encoder the device streams to phones.
//!
//! Usage: `ride-fit <ride-slots.bin> <output-dir> --product NAME --fit-product ID
//! [--ride ID] [--start-utc-ms MS] [--rider-file PATH]`
//!
//! Writes `ride-<id>.fit` for every ride (or the one chosen) and prints one
//! JSON line per ride: its file and size, or why it has none. `--start-utc-ms`
//! dates rides recorded without a clock. The product is the device's, from
//! its manifest. A raw prefix carries no settings. Calories come from power
//! alone unless `--rider-file` supplies the three stored rider bytes (weight,
//! age, sex) for heart-rate estimates.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use vana_domain::Product;
use vana_domain::ride::fit::{Refusal, write_all};
use vana_domain::ride::log::{Kind, SLOT_SIZE, Slot, decode};
use vana_domain::ride::rider::{LENGTH, Rider};

const USAGE: &str = "usage: ride-fit <ride-slots.bin> <output-dir> --product NAME --fit-product ID [--ride ID] [--start-utc-ms MS] [--rider-file PATH]";

fn read_rider(path: &str) -> io::Result<Rider> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take((LENGTH + 1) as u64)
        .read_to_end(&mut bytes)?;
    let bytes = bytes
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "expected exactly 3 bytes"))?;
    Rider::decode(bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid rider profile"))
}

struct Out(Vec<u8>);
impl firmware_services::fit::Sink for Out {
    fn put(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
}

/// Slots `next..end` read on demand by position, so each pass over a ride
/// restarts without holding the prefix in memory.
#[derive(Clone)]
struct Slots<'f> {
    file: &'f std::fs::File,
    next: u64,
    end: u64,
}

impl Iterator for Slots<'_> {
    type Item = Slot;

    fn next(&mut self) -> Option<Slot> {
        use std::os::unix::fs::FileExt;
        if self.next >= self.end {
            return None;
        }
        let mut slot = Slot([0; SLOT_SIZE]);
        if let Err(error) = self
            .file
            .read_exact_at(&mut slot.0, self.next * SLOT_SIZE as u64)
        {
            eprintln!("slot {}: {error}", self.next);
            std::process::exit(1);
        }
        self.next += 1;
        Some(slot)
    }
}

fn main() -> ExitCode {
    run(std::env::args().skip(1))
}

fn run(mut args: impl Iterator<Item = String>) -> ExitCode {
    let (Some(input), Some(output)) = (args.next(), args.next()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let mut only = None;
    let mut start_utc_ms = None;
    let mut name = None;
    let mut fit_id = None;
    let mut rider_file = None;
    while let Some(flag) = args.next() {
        let value = args.next();
        let number = value.as_deref().and_then(|v| v.parse::<u64>().ok());
        match (flag.as_str(), number) {
            ("--ride", Some(id)) => only = u32::try_from(id).ok(),
            ("--start-utc-ms", Some(ms)) => start_utc_ms = Some(ms),
            ("--fit-product", Some(id)) => fit_id = u16::try_from(id).ok(),
            ("--product", _) if value.is_some() => name = value,
            ("--rider-file", _) if value.is_some() && rider_file.is_none() => rider_file = value,
            _ => {
                eprintln!("unknown or malformed argument {flag}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(name), Some(fit_id)) = (name, fit_id) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let rider = match rider_file.as_deref().map(read_rider).transpose() {
        Ok(rider) => rider.unwrap_or_default(),
        Err(error) => {
            eprintln!("--rider-file: {error}");
            return ExitCode::FAILURE;
        }
    };
    let product = Product {
        name: name.leak(),
        fit_id,
    };
    let file = match std::fs::File::open(&input) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("{input}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let count = match file.metadata() {
        Ok(meta) if meta.len() % SLOT_SIZE as u64 == 0 => meta.len() / SLOT_SIZE as u64,
        Ok(_) => {
            eprintln!("{input}: not a whole number of {SLOT_SIZE}-byte slots");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("{input}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let output = PathBuf::from(output);
    if let Err(error) = std::fs::create_dir_all(&output) {
        eprintln!("{}: {error}", output.display());
        return ExitCode::FAILURE;
    }
    let mut failed = false;
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    let all = Slots {
        file: &file,
        next: 0,
        end: count,
    };
    for (index, slot) in all.clone().enumerate() {
        let Some(entry) = decode(&slot) else { continue };
        if entry.kind != Kind::Start || only.is_some_and(|id| id != entry.ride_id) {
            continue;
        }
        let ride = Slots {
            next: index as u64,
            ..all.clone()
        };
        let mut out = Out(Vec::new());
        let line = match write_all(ride, entry.ride_id, rider, &product, start_utc_ms, &mut out) {
            Ok(plan) => {
                let name = format!("ride-{}.fit", entry.ride_id);
                if let Err(error) = std::fs::write(output.join(&name), &out.0) {
                    eprintln!("{name}: {error}");
                    failed = true;
                    continue;
                }
                format!(
                    r#"{{"ride_id":{},"start_slot":{},"fit":"{}","bytes":{},"samples":{},"laps":{},"dated":{}}}"#,
                    entry.ride_id,
                    index,
                    name,
                    plan.size,
                    plan.samples,
                    plan.laps,
                    plan.offset_ms.is_some()
                )
            }
            Err(refusal) => format!(
                r#"{{"ride_id":{},"start_slot":{},"fit":null,"fit_error":"{}"}}"#,
                entry.ride_id,
                index,
                match refusal {
                    Refusal::NoClock => "no UTC in ride; pass --start-utc-ms",
                    Refusal::Empty => "no samples",
                    Refusal::BadClock =>
                        "start time outside FIT dates; --start-utc-ms takes milliseconds",
                }
            ),
        };
        let _ = writeln!(stdout, "{line}");
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use vana_domain::ride::log::{Entry, Sample, commit_word, encode};
    use vana_domain::testing::PRODUCT;

    fn export(dir: &Path, flags: &[&str]) -> ExitCode {
        let args = [
            dir.join("slots").to_str().unwrap().to_owned(),
            dir.join("out").to_str().unwrap().to_owned(),
            "--product".into(),
            PRODUCT.name.into(),
            "--fit-product".into(),
            PRODUCT.fit_id.to_string(),
        ];
        run(args.into_iter().chain(flags.iter().map(|s| s.to_string())))
    }

    #[test]
    fn heart_rate_fit_matches_the_encoder_with_and_without_a_rider_file() {
        let dir = std::env::temp_dir().join(format!("ride-fit-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let samples = [1000, 2000, 3000, 4000].map(|active_ms| Sample {
            active_ms,
            utc_ms: Some(1_700_000_000_000 + active_ms),
            heart_bpm: Some(140),
            ..Sample::default()
        });
        let slots = [
            Entry::event(Kind::Start, 1, 0, 0),
            Entry::batch(1, 1, &samples).unwrap(),
            Entry::event(Kind::Finish, 1, 2, 4000),
        ]
        .map(|entry| {
            let mut slot = encode(&entry);
            slot.0[252..].copy_from_slice(&commit_word().0);
            slot
        });
        let mut file = fs::File::create(dir.join("slots")).unwrap();
        for slot in &slots {
            file.write_all(&slot.0).unwrap();
        }
        let expected = |rider| {
            let mut out = Out(Vec::new());
            write_all(slots.iter(), 1, rider, &PRODUCT, None, &mut out).unwrap();
            out.0
        };
        let profile = dir.join("rider");
        let rider = Rider::decode([70, 30, 1]).unwrap();
        fs::write(&profile, rider.encode()).unwrap();
        let fit = dir.join("out/ride-1.fit");
        assert_eq!(export(&dir, &[]), ExitCode::SUCCESS);
        let default = fs::read(&fit).unwrap();
        assert_eq!(default, expected(Rider::default()));
        let flags = ["--rider-file", profile.to_str().unwrap()];
        assert_eq!(export(&dir, &flags), ExitCode::SUCCESS);
        let with_rider = fs::read(&fit).unwrap();
        assert_ne!(with_rider, default);
        assert_eq!(with_rider, expected(rider));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bad_rider_files_fail_before_export() {
        let dir = std::env::temp_dir().join(format!("ride-fit-bad-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("slots"), []).unwrap();
        let profile = dir.join("rider");
        let flags = ["--rider-file", profile.to_str().unwrap()];
        assert_eq!(export(&dir, &flags), ExitCode::FAILURE);
        for bytes in [
            &[70, 30][..],
            &[70, 30, 1, 0],
            &[29, 30, 1],
            &[70, 9, 1],
            &[70, 30, 3],
        ] {
            fs::write(&profile, bytes).unwrap();
            assert_eq!(export(&dir, &flags), ExitCode::FAILURE);
        }
        assert!(!dir.join("out").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
