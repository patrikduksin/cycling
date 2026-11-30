//! `cargo dev build`: a device's firmware, its stack checks and its
//! application image, from its `devices/<name>/device.toml`.
//!
//! The image, its ELF and the frame report land in `.local` (or
//! `CYCLING_IMAGE_DIR`), where flash and backtrace read them; the target dirs
//! in `.local/firmware*` (or under `CYCLING_FW_TARGET_ROOT`). Each ELF is also
//! archived in the primary checkout's `.local/elf` under the name a panic
//! record's `elf=` gives.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use firmware_build::{Device, Scope};

use crate::{command, git, stack_frames};

/// The firmware compiles with these, and the linked ELF gets the real commit
/// and hash written over them, so a commit that changes no firmware input
/// links nothing.
const COMMIT_PLACEHOLDER: &str = "zcyclingzcommitzplaceholderzzzzzzzzzzzzzzzzzzzzzzzzz";
const HASH_PLACEHOLDER: &str = "zcyclingzhashzplaceholderzzzzzzzzzzzzzzz";
const ARCHIVED_ELVES: usize = 24;
const FRAME_REPORT_TOP: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Build,
    Check,
}

struct Options {
    device: Option<String>,
    variant: Option<String>,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut found = Options {
        device: std::env::var("CYCLING_DEVICE")
            .ok()
            .filter(|d| !d.is_empty()),
        variant: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let slot = match arg.as_str() {
            "--device" => &mut found.device,
            "--variant" => &mut found.variant,
            _ => {
                return Err(format!(
                    "unknown argument {arg}: usage: cargo dev build [--device NAME] [--variant NAME]"
                ));
            }
        };
        *slot = Some(args.next().ok_or(format!("{arg} needs a value"))?.clone());
    }
    Ok(found)
}

/// The dev shell's pinned Xtensa toolchain, which goes first on `PATH` for
/// the firmware build only.
struct Toolchain {
    path: OsString,
}

impl Toolchain {
    fn from_env() -> Result<Self, String> {
        let root = std::env::var_os("CYCLING_ESP_TOOLCHAIN")
            .map(PathBuf::from)
            .ok_or("Enter the dev shell first: nix develop (docs/dev-setup.md).")?;
        let mut entries = vec![root.join("bin"), root.join("xtensa-esp-elf/bin")];
        entries.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let path = std::env::join_paths(entries).map_err(|e| e.to_string())?;
        Ok(Toolchain { path })
    }

    /// `program` as the build finds it on its `PATH`.
    fn which(&self, program: &str) -> Result<PathBuf, String> {
        std::env::split_paths(&self.path)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| format!("{program} is not on the firmware build's PATH"))
    }
}

pub fn build(root: &Path, args: &[String], verb: Verb) -> Result<(), String> {
    let options = options(args)?;
    let toolchain = Toolchain::from_env()?;
    let device = firmware_build::select(&root.join("devices"), options.device.as_deref())
        .map_err(|e| e.to_string())?;
    let variant = options.variant.as_deref();
    let features = device.features(variant).map_err(|e| e.to_string())?;
    let architecture = device.architecture();
    let target_root = std::env::var_os("CYCLING_FW_TARGET_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".local"));
    let image_dir = root.join(std::env::var_os("CYCLING_IMAGE_DIR").unwrap_or(".local".into()));
    fs::create_dir_all(root.join(".local")).map_err(|e| e.to_string())?;
    fs::create_dir_all(&image_dir).map_err(|e| format!("{}: {e}", image_dir.display()))?;
    let partitions = image_dir.join("partitions.csv");
    fs::write(&partitions, device.partition_csv()).map_err(|e| e.to_string())?;
    let firmware_target = target_root.join(match variant {
        Some(variant) => format!("firmware-{variant}"),
        None => "firmware".to_owned(),
    });

    let commit = git(&["rev-parse", "--short=12", "HEAD"]).ok_or("git rev-parse HEAD failed")?;
    let commit_placeholder = &COMMIT_PLACEHOLDER[..commit.len()];
    let rustc = match std::env::var_os("RUSTC") {
        Some(rustc) => PathBuf::from(rustc),
        None => toolchain.which("rustc")?,
    };
    let rustc_version = firmware_build::toolchain(rustc.as_os_str()).map_err(|e| e.to_string())?;
    // VANA builds with no features of its own; c606's build script checks
    // cargo built it so.
    let vana_features = "";
    let build =
        firmware_build::name_build(root, Scope::Tree, &features, vana_features, &rustc_version)
            .map_err(|e| e.to_string())?;

    // Script tiles' runtime (packages/wamr) is C, built with the chip's GCC.
    let cc_target = device.target.replace('-', "_");
    let verb_name = match verb {
        Verb::Build => "build",
        Verb::Check => "check",
    };
    let mut cargo = command(toolchain.which("cargo")?, root);
    cargo
        .env("PATH", &toolchain.path)
        .env(
            format!("CC_{cc_target}"),
            format!("{}gcc", architecture.binutils),
        )
        .env(
            format!("AR_{cc_target}"),
            format!("{}ar", architecture.binutils),
        )
        .env("CYCLING_VANA_FEATURES", vana_features)
        .env("CYCLING_BUILD_DIRTY", if build.dirty { "1" } else { "0" })
        .env("CYCLING_BUILD_COMMIT", commit_placeholder)
        .env("CYCLING_BUILD_HASH", HASH_PLACEHOLDER)
        // sccache keys every rustc call on all CARGO_* variables: an exported
        // per-worktree CARGO_TARGET_DIR would keep every worktree's builds apart.
        .env_remove("CARGO_TARGET_DIR")
        .arg(verb_name)
        .arg("--target-dir")
        .arg(&firmware_target)
        .args([
            "-p",
            &device.package,
            "--bin",
            &device.bin,
            "--profile",
            "firmware",
            "--locked",
        ])
        .args([
            "--no-default-features",
            "--features",
            &features,
            "--target",
            &device.target,
        ]);
    run(&mut cargo)?;
    if verb == Verb::Check {
        return Ok(());
    }

    let linked = firmware_target
        .join(&device.target)
        .join("firmware")
        .join(&device.bin);
    let elf = image_dir.join("cycling.elf");
    let stamped = stamp(
        &fs::read(&linked).map_err(|e| format!("{}: {e}", linked.display()))?,
        &[
            (commit_placeholder, &commit),
            (HASH_PLACEHOLDER, &build.name),
        ],
    )?;
    fs::write(&elf, stamped).map_err(|e| e.to_string())?;

    check_stack_region(&device, &toolchain, &elf)?;
    // The maintenance image runs no VANA frames and has no budgets.
    if variant.is_none() {
        check_frames(
            &device,
            &toolchain,
            &elf,
            &image_dir.join("stack-frames.md"),
        )?;
    }
    let mut espflash = command("espflash", root);
    espflash
        .args([
            "save-image",
            "--chip",
            &device.chip,
            "--flash-mode",
            &device.flash_mode,
        ])
        .args(["--flash-freq", &device.flash_freq])
        .args(["--flash-size", &format!("{}mb", device.flash_size >> 20)])
        .arg("--partition-table")
        .arg(&partitions)
        .args(["--target-app-partition", &device.app_partition])
        .arg(&elf)
        .arg(image_dir.join("cycling.bin"));
    run(&mut espflash)?;

    let mut name = commit;
    if build.dirty {
        name += "-dirty";
    }
    if let Some(variant) = variant {
        name += &format!("-{variant}");
    }
    archive_elf(root, &elf, &name)
}

fn run(command: &mut std::process::Command) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|e| format!("{:?}: {e}", command.get_program()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{:?} failed: {status}", command.get_program()))
    }
}

/// `elf` with each placeholder replaced by its value of the same length.
fn stamp(elf: &[u8], stamps: &[(&str, &str)]) -> Result<Vec<u8>, String> {
    let mut out = elf.to_vec();
    for (placeholder, value) in stamps {
        let (placeholder, value) = (placeholder.as_bytes(), value.as_bytes());
        if placeholder.len() != value.len() {
            return Err(format!(
                "placeholder {:?} and value {:?} differ in length",
                String::from_utf8_lossy(placeholder),
                String::from_utf8_lossy(value)
            ));
        }
        let mut found = false;
        let mut at = 0;
        while let Some(offset) = out[at..]
            .windows(placeholder.len())
            .position(|w| w == placeholder)
        {
            let start = at + offset;
            out[start..start + value.len()].copy_from_slice(value);
            at = start + value.len();
            found = true;
        }
        if !found {
            return Err(format!(
                "placeholder {:?} is not in the ELF: the firmware no longer embeds it as a string, so stamping cannot name its build",
                String::from_utf8_lossy(placeholder)
            ));
        }
    }
    Ok(out)
}

/// The main stack is the internal DRAM that statics and the heap leave. Each
/// task and VANA's frame preparation run on it, so growing statics silently
/// shrinks it until boot overflows the stack guard (#167). Fail the build
/// first: keep new state out of internal RAM, or measure STATUS
/// stack_untouched on the device and lower `[build].stack_budget` deliberately.
fn check_stack_region(device: &Device, toolchain: &Toolchain, elf: &Path) -> Result<(), String> {
    let architecture = device.architecture();
    let nm = toolchain.which(&format!("{}nm", architecture.binutils))?;
    let out = std::process::Command::new(&nm)
        .arg(elf)
        .output()
        .map_err(|e| format!("{}: {e}", nm.display()))?;
    let symbols = String::from_utf8_lossy(&out.stdout);
    let address = |symbol: &str| {
        symbols
            .lines()
            .find_map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                (fields.len() == 3 && fields[2] == symbol)
                    .then(|| u64::from_str_radix(fields[0], 16).ok())?
            })
            .ok_or(format!("{symbol} is not in {}", elf.display()))
    };
    let bytes = address(architecture.stack_start)? as i64 - address(architecture.stack_end)? as i64;
    let budget = device.stack_budget as i64;
    println!("Main stack region: {bytes} bytes (budget {budget})");
    if bytes < budget {
        return Err(format!(
            "The main stack region is below its budget: internal DRAM statics grew by {} bytes too many.",
            budget - bytes
        ));
    }
    Ok(())
}

/// The region's size says nothing of what one frame takes from it (#205
/// found a 30 KB console frame). Each heavy frame has a budget in
/// stack-frames.toml; a frame past its budget fails the build, naming it.
fn check_frames(
    device: &Device,
    toolchain: &Toolchain,
    elf: &Path,
    report: &Path,
) -> Result<(), String> {
    let objdump = toolchain.which(&format!("{}objdump", device.architecture().binutils))?;
    let budgets = device.root.join("stack-frames.toml");
    let file = budgets
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rules = stack_frames::load_rules(&budgets)?;
    let frames = stack_frames::assess(
        &stack_frames::parse(&stack_frames::disassemble(&objdump, elf)?)?,
        &rules,
    );
    let notes = stack_frames::warnings(&frames, &rules, &file);
    let table = stack_frames::report(&frames, &rules, FRAME_REPORT_TOP, &notes);
    print!("{table}");
    fs::write(report, &table).map_err(|e| e.to_string())?;
    let failures = stack_frames::failures(&frames, &rules, &file);
    if failures.is_empty() {
        return Ok(());
    }
    for failure in &failures {
        eprintln!("{failure}");
    }
    let elf = fs::canonicalize(elf).unwrap_or_else(|_| elf.to_owned());
    Err(format!(
        "Keep big temporaries out of stack frames, as 40aa736 (#205) did. For a deliberate change, \
         print this build's table with each budget at its frame + max(1 KiB, 10%):\n  cargo dev stack-frames {} --suggest",
        elf.display()
    ))
}

/// `cargo dev stack-frames <ELF> [--suggest] [--top N] [--device NAME]`.
pub fn report(root: &Path, args: &[String]) -> Result<(), String> {
    let usage = "usage: cargo dev stack-frames <ELF> [--suggest] [--top N] [--device NAME]";
    let mut elf = None;
    let mut suggest = false;
    let mut top = FRAME_REPORT_TOP;
    let mut device = std::env::var("CYCLING_DEVICE")
        .ok()
        .filter(|d| !d.is_empty());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--suggest" => suggest = true,
            "--top" => top = args.next().and_then(|n| n.parse().ok()).ok_or(usage)?,
            "--device" => device = Some(args.next().ok_or(usage)?.clone()),
            path if elf.is_none() && !path.starts_with('-') => elf = Some(PathBuf::from(path)),
            _ => return Err(usage.to_owned()),
        }
    }
    let elf = elf.ok_or(usage)?;
    let toolchain = Toolchain::from_env()?;
    let device = firmware_build::select(&root.join("devices"), device.as_deref())
        .map_err(|e| e.to_string())?;
    let objdump = toolchain.which(&format!("{}objdump", device.architecture().binutils))?;
    let budgets = device.root.join("stack-frames.toml");
    let file = budgets
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rules = stack_frames::load_rules(&budgets)?;
    let frames = stack_frames::assess(
        &stack_frames::parse(&stack_frames::disassemble(&objdump, &elf)?)?,
        &rules,
    );
    let notes = stack_frames::warnings(&frames, &rules, &file);
    if suggest {
        for note in notes {
            eprintln!("Dropped: {}", note.trim_start_matches("WARNING: "));
        }
        print!("{}", stack_frames::suggest(&frames, &rules));
    } else {
        print!("{}", stack_frames::report(&frames, &rules, top, &notes));
    }
    Ok(())
}

/// Written under a temporary name, then moved, so parallel builds never leave
/// a torn file; the newest [`ARCHIVED_ELVES`] are kept.
fn archive_elf(root: &Path, elf: &Path, name: &str) -> Result<(), String> {
    let archive = firmware_build::main_checkout(root).join(".local/elf");
    fs::create_dir_all(&archive).map_err(|e| e.to_string())?;
    let scratch = archive.join(format!(".{name}.elf.{}", std::process::id()));
    fs::copy(elf, &scratch).map_err(|e| e.to_string())?;
    fs::rename(&scratch, archive.join(format!("{name}.elf"))).map_err(|e| e.to_string())?;
    // Best effort: a concurrent build in another worktree may prune the same files.
    let Ok(entries) = fs::read_dir(&archive) else {
        return Ok(());
    };
    let mut kept: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|e| e == "elf")
                && !path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .filter_map(|path| Some((fs::metadata(&path).ok()?.modified().ok()?, path)))
        .collect();
    kept.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    for (_, old) in kept.into_iter().skip(ARCHIVED_ELVES) {
        let _ = fs::remove_file(old);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::stamp;

    #[test]
    fn stamping_replaces_every_placeholder_in_place() {
        let elf = b"..zcommitz..zhashz..zcommitz";
        let out = stamp(elf, &[("zcommitz", "abcdef12"), ("zhashz", "001122")]).unwrap();
        assert_eq!(out, b"..abcdef12..001122..abcdef12");
    }

    #[test]
    fn a_missing_placeholder_or_a_value_of_another_length_is_refused() {
        assert!(
            stamp(b"none here", &[("zcommitz", "abcdef12")])
                .unwrap_err()
                .contains("not in the ELF")
        );
        assert!(
            stamp(b"zcommitz", &[("zcommitz", "abc")])
                .unwrap_err()
                .contains("differ in length")
        );
    }
}
