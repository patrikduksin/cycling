mod affected;
mod firmware;
mod ram_only;
mod stack_frames;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// A step that starts this binary again, so the firmware job never waits on
/// the cargo lock the test job's build holds.
const XTASK: &str = "xtask";

const NEXTEST: &[&str] = &[
    "nextest",
    "run",
    "--workspace",
    "--locked",
    "--no-default-features",
];

struct Job {
    name: &'static str,
    env: &'static [(&'static str, &'static str)],
    steps: Vec<Vec<String>>,
}

fn step(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn nextest(tests: &affected::Tests) -> Vec<String> {
    let mut args = step(NEXTEST);
    if let Some(filter) = tests.filter() {
        args.extend(["-E".to_owned(), filter]);
    }
    args
}

fn jobs(tests: &affected::Tests) -> Vec<Job> {
    let mut test = step(&["cargo"]);
    test.extend(nextest(tests));
    let mut jobs = vec![
        Job {
            name: "firmware",
            env: &[("CYCLING_IMAGE_DIR", ".local/ci")],
            steps: vec![step(&[XTASK, "dev", "build"])],
        },
        Job {
            name: "test",
            env: &[],
            steps: vec![test],
        },
        Job {
            name: "lint",
            // clippy has its own target dir so it does not queue on the test build's lock.
            env: &[("CARGO_TARGET_DIR", "target/clippy")],
            steps: vec![
                step(&[
                    "cargo",
                    "clippy",
                    "--workspace",
                    "--all-targets",
                    "--locked",
                    "--no-default-features",
                    "--features",
                    "shell-simulator/live",
                    "--",
                    "-D",
                    "warnings",
                ]),
                step(&[XTASK, "dev", "check-format"]),
            ],
        },
    ];
    let blood = match tests {
        affected::Tests::All { .. } => true,
        affected::Tests::Affected { changes, .. } => changes.iter().any(|(path, _)| {
            path.starts_with("packages/firmware/blood/")
                || path == "packages/dev/simulator/tests/blood.rs"
                || path.starts_with("packages/dev/simulator/tests/blood/")
                || path == "packages/dev/src/device/transfer.rs"
                || path == "packages/dev/src/device/volumes.rs"
                || path == "packages/dev/src/device/volumes/blood.rs"
                || path == "packages/firmware/vana/web/src/index.html"
        }),
    };
    if blood {
        jobs.push(Job {
            name: "blood",
            env: &[],
            steps: vec![step(&[
                "nix",
                "develop",
                ".#blood",
                "-c",
                "packages/firmware/blood/check",
                "--reference",
            ])],
        });
    }
    // Only a change the selection runs everything for reaches vendor/.
    if matches!(tests, affected::Tests::All { .. }) {
        jobs.push(Job {
            name: "trouble-host",
            env: &[],
            steps: vec![step(&[
                "cargo",
                "test",
                "--manifest-path",
                "vendor/trouble-host/Cargo.toml",
                "--lib",
                "--locked",
                "--features",
                "security,peripheral,central,gatt",
            ])],
        });
    }
    jobs
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = match git(&["rev-parse", "--show-toplevel"]) {
        Some(root) => PathBuf::from(root),
        None => return fail("run inside a checkout of the cycling repository"),
    };
    match args.split_first() {
        Some((task, [])) if task == "ci" => ci(&root, false),
        Some((task, [all])) if task == "ci" && all == "--all" => ci(&root, true),
        Some((task, rest)) if task == "t" => t(&root, rest),
        Some((task, rest)) if task == "dev" => dev(&root, rest),
        _ => fail(
            "usage: cargo t [--all | nextest args...] | cargo ci [--all] | cargo dev <task> [args...]",
        ),
    }
}

fn every_test() -> affected::Tests {
    affected::Tests::All {
        why: "--all".into(),
    }
}

/// `cargo t` runs the tests the checkout's changes can affect, `--all` every
/// test, and any other arguments go to nextest over the whole workspace.
fn t(root: &Path, args: &[String]) -> ExitCode {
    let (tests, rest) = match args {
        [] => (affected::select(root), args),
        [all] if all == "--all" => (every_test(), &[][..]),
        _ => (
            affected::Tests::All {
                why: "arguments go to nextest over the whole workspace".into(),
            },
            args,
        ),
    };
    eprintln!("cargo t: {}", tests.summary());
    let error = command("cargo", root)
        .args(nextest(&tests))
        .args(rest)
        .exec();
    fail(&format!("cargo did not start: {error}"))
}

fn fail(message: &str) -> ExitCode {
    eprintln!("xtask: {message}");
    ExitCode::FAILURE
}

fn dev(root: &Path, args: &[String]) -> ExitCode {
    if args
        .first()
        .is_none_or(|first| matches!(first.as_str(), "-h" | "--help" | "help"))
    {
        println!("{}\n{HOST_USAGE}", device::usage());
        return ExitCode::SUCCESS;
    }
    let done = match args.split_first() {
        Some((op, rest)) if op == "build" => firmware::build(root, rest, firmware::Verb::Build),
        Some((op, rest)) if op == "check-firmware" => {
            firmware::build(root, rest, firmware::Verb::Check)
        }
        Some((op, rest)) if op == "stack-frames" => firmware::report(root, rest),
        Some((op, [])) if op == "check-format" => check_changed_format(root),
        Some((op, [])) if op == "release-check" => return release_check(root),
        Some((op, rest)) if let Some(code) = device::run(root, op, rest) => return code,
        Some((op, rest)) if op == "trace" || op == "replay" => {
            let error = command("bash", root)
                .arg(root.join("packages/dev/simulator/trace.sh"))
                .arg(op)
                .args(rest)
                .exec();
            return fail(&format!("trace.sh did not start: {error}"));
        }
        Some((op, rest)) if op == "build-hash" => build_hash(root, rest),
        Some((op, rest)) if op == "fuzz" => {
            let corpus = device::Paths::of(root).device_local.join("ride-trace");
            let error = command("cargo", root)
                .args(["run", "-q", "-p", "shell-simulator", "--locked"])
                .args(["--no-default-features", "--bin", "fuzz", "--", "--corpus"])
                .arg(corpus)
                .args(["--out", ".local/fuzz"])
                .args(rest)
                .exec();
            return fail(&format!("cargo did not start: {error}"));
        }
        Some((op, _)) => return fail(&format!("unknown op {op}: cargo dev --help lists them")),
        None => unreachable!("an empty cargo dev prints its usage"),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(&message),
    }
}

const HOST_USAGE: &str = "\
Host ops:
  build              the firmware image into .local (--release, --variant NAME, --device NAME)
  check-firmware     cargo check of the firmware for its target, without the link
  stack-frames ELF   the largest stack frames against stack-frames.toml (--suggest, --top N)
  stack-frames --blood ELF
                     check individual frame budgets in a native Blood C606 ELF
  trace CMD TRACE    read a ride trace: summary, timeline, find, otlp, diff, cut, shrink,
                     dump, undump, bundle, corpus (--help; skill: ride-trace)
  replay TRACE       replay a ride trace under this build (--from, --to, --mode, --set)
  fuzz               random rides, faults and presses in the twin, each session
                     reproducible from its seed, with the primary checkout's
                     .local/ride-trace as corpus and findings in .local/fuzz
                     (--minutes N | --seed S | --seeds A-B | --fixed; --help)";

fn build_hash(root: &Path, args: &[String]) -> Result<(), String> {
    let builds = firmware_build::builds_dir(root);
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["relate", a, b] => {
            println!("{}", firmware_build::relate(&builds, a, b));
            Ok(())
        }
        ["built-from", build, revision] => {
            // Exit 1 without a word when it was not: trace.sh asks this as a question.
            if !firmware_build::built_from(root, build, revision).map_err(|e| e.to_string())? {
                std::process::exit(1);
            }
            Ok(())
        }
        ["listing", build] => {
            let listing = std::fs::read_to_string(builds.join(build).join("listing"))
                .map_err(|_| format!("build {build} is not archived on this machine"))?;
            print!("{listing}");
            Ok(())
        }
        _ => Err(
            "usage: cargo dev build-hash relate A B | built-from BUILD REV | listing BUILD".into(),
        ),
    }
}

fn check_changed_format(root: &Path) -> Result<(), String> {
    let root_arg = root.to_str().ok_or("the checkout path is not UTF-8")?;
    let head = git(&["-C", root_arg, "rev-parse", "HEAD"]).ok_or("no HEAD")?;
    let Some(base) =
        git(&["-C", root_arg, "merge-base", "HEAD", "origin/main"]).filter(|base| *base != head)
    else {
        return check_all_format(root);
    };
    let changed = git(&[
        "-C",
        root_arg,
        "diff",
        "--name-only",
        "--diff-filter=d",
        &base,
        "--",
        "*.rs",
        "*rustfmt.toml",
        "*Cargo.toml",
        "flake.lock",
        "nix",
    ])
    .ok_or("git diff failed")?;
    if changed.lines().any(|file| !file.ends_with(".rs")) {
        return check_all_format(root);
    }
    let metadata = command("cargo", root)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .args(["--offline"])
        .output()
        .map_err(|error| format!("cargo metadata did not start: {error}"))?;
    let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout)
        .map_err(|error| format!("cargo metadata: {error}"))?;
    let members: Vec<(PathBuf, &str)> = (metadata["packages"].as_array().into_iter().flatten())
        .filter_map(|package| {
            let dir = Path::new(package["manifest_path"].as_str()?).parent()?;
            Some((
                dir.strip_prefix(root).ok()?.to_owned(),
                package["edition"].as_str()?,
            ))
        })
        .collect();
    if members.is_empty() {
        return check_all_format(root);
    }
    let mut by_edition: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for file in changed.lines() {
        if let Some((_, edition)) = members
            .iter()
            .find(|(dir, _)| Path::new(file).starts_with(dir))
        {
            by_edition.entry(edition).or_default().push(file);
        }
    }
    for (edition, files) in by_edition {
        let formatted = command("rustfmt", root)
            .args(["--check", "--edition", edition])
            .args(&files)
            .status()
            .map_err(|error| format!("rustfmt did not start: {error}"))?;
        if !formatted.success() {
            return Err("rustfmt would change these files: run cargo fmt".into());
        }
    }
    Ok(())
}

/// What the changed files cannot answer: main itself, and a change to the
/// formatter, its configuration or an edition.
fn check_all_format(root: &Path) -> Result<(), String> {
    let formatted = command("cargo", root)
        .args(["fmt", "--all", "--", "--check"])
        .status()
        .map_err(|error| format!("cargo fmt did not start: {error}"))?;
    if formatted.success() {
        Ok(())
    } else {
        Err("rustfmt would change these files: run cargo fmt".into())
    }
}

fn clean_head() -> Result<String, &'static str> {
    match git(&["status", "--porcelain", "--untracked-files=normal"]) {
        Some(status) if status.is_empty() => {}
        Some(_) => return Err("cargo ci checks a commit: commit or stash every change first"),
        None => return Err("git status failed"),
    }
    git(&["rev-parse", "HEAD"]).ok_or("no HEAD")
}

fn ci(root: &Path, all: bool) -> ExitCode {
    let head = match clean_head() {
        Ok(head) => head,
        Err(message) => return fail(message),
    };
    let tests = if all {
        every_test()
    } else {
        affected::select(root)
    };
    println!("cargo ci tests {}", tests.summary());
    let jobs = jobs(&tests);
    let logs = root.join("target/ci");
    if let Err(error) = fs::create_dir_all(&logs) {
        return fail(&format!("{}: {error}", logs.display()));
    }
    // The test job relinks target/debug/xtask, so the jobs start a copy.
    let xtask = logs.join("xtask");
    if let Err(error) = std::env::current_exe().and_then(|exe| fs::copy(exe, &xtask)) {
        return fail(&format!("{}: {error}", xtask.display()));
    }
    let xtask = &xtask;
    let started = Instant::now();
    let results: Vec<(&Job, PathBuf, Duration, bool)> = thread::scope(|scope| {
        let running: Vec<_> = jobs
            .iter()
            .map(|job| {
                let log = logs.join(format!("{}.log", job.name));
                scope.spawn(move || {
                    let began = Instant::now();
                    let passed = run(root, job, &log, xtask);
                    (job, log, began.elapsed(), passed)
                })
            })
            .collect();
        running
            .into_iter()
            .map(|job| job.join().expect("a job thread panicked"))
            .collect()
    });
    let total = started.elapsed();

    for (job, log, _, passed) in &results {
        if !passed {
            let text = fs::read_to_string(log).unwrap_or_default();
            let tail: Vec<&str> = text.lines().rev().take(60).collect();
            eprintln!(
                "--- {} failed; the last lines of {}:",
                job.name,
                log.display()
            );
            for line in tail.into_iter().rev() {
                eprintln!("{line}");
            }
        }
    }
    println!("{:<14} {:>7}  result", "job", "wall");
    for (job, _, wall, passed) in &results {
        let result = if *passed { "pass" } else { "FAIL" };
        println!("{:<14} {:>6.1}s  {result}", job.name, wall.as_secs_f64());
    }
    if !matches!(tests, affected::Tests::All { .. }) {
        println!("{:<14} {:>7}  vendor/ unchanged", "trouble-host", "-");
    }
    println!("{:<14} {:>6.1}s", "total", total.as_secs_f64());

    if clean_head().as_ref() != Ok(&head) {
        return fail("the tree changed while the jobs ran: commit, then run cargo ci again");
    }
    let passed = results.iter().all(|(_, _, _, passed)| *passed);
    let (state, description) = if passed {
        (
            "success",
            format!(
                "cargo ci passed in {:.0} s, {}",
                total.as_secs_f64(),
                match tests {
                    affected::Tests::All { .. } => "every test",
                    affected::Tests::Affected { .. } => "affected tests",
                }
            ),
        )
    } else {
        let failed: Vec<&str> = results
            .iter()
            .filter(|(_, _, _, passed)| !passed)
            .map(|(job, _, _, _)| job.name)
            .collect();
        ("failure", format!("cargo ci failed: {}", failed.join(", ")))
    };
    let posted = post_status(root, &head, "ci", state, &description);
    if !posted {
        eprintln!(
            "xtask: the ci status was not posted on {head}: push it, then run cargo ci again"
        );
    }
    if passed && posted {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn release_check(root: &Path) -> ExitCode {
    let head = match clean_head() {
        Ok(head) => head,
        Err(message) => return fail(message),
    };
    let started = Instant::now();
    let built = std::env::current_exe().is_ok_and(|xtask| {
        command(xtask, root)
            .args(["dev", "build", "--release"])
            .env("CYCLING_IMAGE_DIR", ".local/release")
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    });
    if clean_head().as_ref() != Ok(&head) {
        return fail("the tree changed while the release image built: run it again");
    }
    let wall = started.elapsed().as_secs_f64();
    let (state, description) = if built {
        (
            "success",
            format!("release image and stack checks passed in {wall:.0} s"),
        )
    } else {
        (
            "failure",
            "release image or its stack checks failed: cargo dev build --release".to_owned(),
        )
    };
    if !post_status(root, &head, "release", state, &description) {
        return fail(&format!("the release status was not posted on {head}"));
    }
    if built {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn post_status(root: &Path, head: &str, context: &str, state: &str, description: &str) -> bool {
    command("gh", root)
        .args(["api", "--silent", "-X", "POST"])
        .arg(format!("repos/{{owner}}/{{repo}}/statuses/{head}"))
        .args([
            "-f",
            &format!("state={state}"),
            "-f",
            &format!("context={context}"),
        ])
        .args(["-f", &format!("description={description}")])
        .status()
        .is_ok_and(|status| status.success())
}

fn run(root: &Path, job: &Job, log: &Path, xtask: &Path) -> bool {
    let Ok(out) = File::create(log) else {
        return false;
    };
    job.steps.iter().all(|step| {
        let (Ok(stdout), Ok(stderr)) = (out.try_clone(), out.try_clone()) else {
            return false;
        };
        let program = match step[0].as_str() {
            XTASK => xtask.as_os_str(),
            program => program.as_ref(),
        };
        let mut log = out.try_clone().ok();
        match command(program, root)
            .args(&step[1..])
            .envs(job.env.iter().copied())
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .status()
        {
            Ok(status) => status.success(),
            Err(error) => {
                if let Some(log) = &mut log {
                    let _ = writeln!(log, "{} did not start: {error}", program.display());
                }
                false
            }
        }
    })
}

/// sccache keys a compile on every `CARGO_*` variable, so a nested build must
/// not inherit the ones `cargo run` set for this binary.
fn command(program: impl AsRef<OsStr>, root: &Path) -> Command {
    let mut command = Command::new(program);
    command.current_dir(root);
    for (name, _) in std::env::vars() {
        if name.starts_with("CARGO_PKG_")
            || matches!(
                name.as_str(),
                "CARGO_MANIFEST_DIR"
                    | "CARGO_MANIFEST_PATH"
                    | "CARGO_CRATE_NAME"
                    | "CARGO_BIN_NAME"
                    | "CARGO_PRIMARY_PACKAGE"
            )
        {
            command.env_remove(name);
        }
    }
    command
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
