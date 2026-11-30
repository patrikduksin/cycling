//! The device ops on the volumes, rides, workouts and harness.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

use crate::console::{Console, REPLY_SECONDS};
use crate::usb::{DeviceLock, Port};
use crate::{Args, Paths, Result, harness, rides, scenario, transfer, volumes, workout};

pub const OPS: &[&str] = &[
    "volumes",
    "files",
    "store",
    "terrain-write",
    "terrain-verify",
    "ride-export",
    "ride-clear",
    "workout-load",
    "screenshot",
    "latency",
    "harness",
    "devices",
];

pub const USAGE: &str =
    "  volumes inspect|init       the MMC volume table, terrain pack, FILES and STORE; init writes
                             the default table over a blank or lost region
  terrain-write FILE --tag T install a terrain pack, resumable (--verify, --restart, --force)
  terrain-verify FILE        compare the installed pack with FILE, chunk by chunk on the device
  files list|put NAME PATH|get NAME PATH|delete NAME|format --confirm
  store list [DIR/]|get NAME PATH|delete NAME|format --confirm
  ride-export                the ride prefix as raw, JSON and GPX in .local/exports/<ns>
                             (--medium bulk, --format fit, --from EXPORT, --start-utc-ms MS)
  ride-clear EXPORT          clear the journal after the device proves it holds EXPORT
  workout-load FILE          put a workout JSON on the device as today's workout (--dry-run)
  screenshot [PNG]           the next frame sent to the panel (--scale N, --press BUTTON...)
  latency                    press-to-frame time and idle frame rate (--press, --count, --setup)
  harness run [NAME]         a harness scenario (--scenario FILE): input-screen, frames
  devices --check            compare the unit's FITTED reply with its devices/*/device.toml
  trace pull [FILE]          copy the newest (or a named) trace into .local/traces/ and judge it
                             under the build that recorded it (--json, --copy-only)
  trace nightly              pull each new ride, judge it, replay it under this build and file
                             an issue once per failure (--install: a 03:00 systemd user timer)
  trace upgrade TRACE...     re-encode traces in this checkout's format (--patch BACKPORT)
  replay TRACE --against REV replay under this checkout and under REV and say where they part";

fn print(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap());
}

fn session<'c, T>(
    console: &'c mut Console,
    work: impl FnOnce(&mut transfer::Session<crate::console::UsbLink<'c>>) -> Result<T>,
) -> Result<T> {
    Ok(transfer::with(console.transfer()?, work)?.0)
}

fn reload_today(console: &mut Console, result: &mut Value) -> Result<()> {
    let reply = console.command("WORKOUT LOAD", REPLY_SECONDS)?;
    result["today"] = json!(format!("{} {}", reply.status, reply.data).trim_end());
    Ok(())
}

fn confirmed(args: &mut Args, what: &str) -> Result<()> {
    if !args.take_flag("confirm") {
        return Err(format!("{what} erases every file; pass --confirm"));
    }
    Ok(())
}

fn file_arg(words: &mut std::vec::IntoIter<String>, what: &str) -> Result<String> {
    words.next().ok_or(format!("{what} is missing"))
}

pub fn run(
    paths: &Paths,
    op: &str,
    mut args: Args,
    port: Option<String>,
    device: Option<&str>,
) -> Result<ExitCode> {
    if op == "ride-export"
        && let Some(source) = args.take_value("from")?
    {
        if args.take_value("format")?.as_deref() != Some("fit") {
            return Err("--from needs --format fit".into());
        }
        let start = args
            .take_value("start-utc-ms")?
            .map(|ms| {
                ms.parse()
                    .map_err(|_| "--start-utc-ms is whole milliseconds")
            })
            .transpose()?;
        args.done()?;
        let rides = rides::write_fit(&paths.root, Path::new(&source), start, device)?;
        print(&rides);
        eprintln!("FIT files are listed in {source}/fit.json");
        return Ok(ExitCode::SUCCESS);
    }
    if op == "workout-load" && args.take_flag("dry-run") {
        let mut words = args.rest()?.into_iter();
        let data = workout_bytes(&file_arg(&mut words, "the workout JSON")?)?;
        println!(
            "{}",
            json!({"name": volumes::TODAY_WORKOUT, "length": data.len(), "crc32": format!("{:08x}", crc32fast::hash(&data))})
        );
        return Ok(ExitCode::SUCCESS);
    }
    let lock = DeviceLock::acquire(paths)?;
    let resolve = || lock.port(port.as_deref(), paths);
    match op {
        "volumes" | "files" | "store" | "terrain-write" | "terrain-verify" => {
            volume_op(paths, op, args, &resolve)
        }
        "ride-export" => {
            let medium =
                rides::Medium::parse(&args.take_value("medium")?.unwrap_or("internal".into()))?;
            let fit = match args.take_value("format")?.as_deref() {
                None | Some("raw") => false,
                Some("fit") => true,
                Some(other) => return Err(format!("--format is raw or fit, not {other}")),
            };
            let start = args
                .take_value("start-utc-ms")?
                .map(|ms| {
                    ms.parse()
                        .map_err(|_| "--start-utc-ms is whole milliseconds")
                })
                .transpose()?;
            let output = match args.take_value("output")? {
                Some(output) => PathBuf::from(output),
                None => paths
                    .root
                    .join(format!(".local/exports/{}", crate::nanos())),
            };
            args.done()?;
            std::fs::create_dir_all(output.parent().unwrap_or(Path::new(".")))
                .map_err(|e| e.to_string())?;
            private_dir(&output)?;
            let mut console = Console::open(&resolve()?, &output.join("usb.log"))?;
            let summary = rides::export(&mut console, &output, medium)?;
            drop(console);
            if fit {
                let rides = rides::write_fit(&paths.root, &output, start, device)?;
                let written = rides.as_array().map_or(0, |rides| {
                    rides.iter().filter(|ride| !ride["fit"].is_null()).count()
                });
                eprintln!(
                    "{written} FIT files are listed in {}",
                    output.join("fit.json").display()
                );
            }
            let mut kept = json!({});
            for key in [
                "medium",
                "store_id",
                "generation",
                "upper_bound",
                "status",
                "raw_sha256",
                "ride_count",
            ] {
                if let Some(value) = summary.get(key) {
                    kept[key] = value.clone();
                }
            }
            print(&kept);
            eprintln!(
                "Rides and their files are listed in {}/manifest.json",
                shown(&paths.root, &output)
            );
            println!("{}", shown(&paths.root, &output));
            Ok(ExitCode::SUCCESS)
        }
        "ride-clear" => {
            let medium = args
                .take_value("medium")?
                .map(|word| rides::Medium::parse(&word))
                .transpose()?;
            let mut words = args.rest()?.into_iter();
            let export = PathBuf::from(file_arg(&mut words, "the export directory")?);
            let export = rides::ExportOnDisk::read(&export)?;
            if medium.is_some_and(|medium| medium != export.medium()) {
                return Err("the export is not of that medium".into());
            }
            let (directory, _) = paths.evidence("tests")?;
            let mut console = Console::open(&resolve()?, &directory.join("usb.log"))?;
            let verified = rides::verify(&mut console, &export)?;
            let summary = rides::clear(verified)?;
            std::fs::write(
                directory.join("summary.json"),
                serde_json::to_string_pretty(&summary).unwrap(),
            )
            .map_err(|e| e.to_string())?;
            print(&summary);
            Ok(ExitCode::SUCCESS)
        }
        "workout-load" => {
            let mut words = args.rest()?.into_iter();
            let data = workout_bytes(&file_arg(&mut words, "the workout JSON")?)?;
            let (directory, _) = paths.evidence("tests")?;
            let mut console = Console::open(&resolve()?, &directory.join("usb.log"))?;
            let mut entry = session(&mut console, |session| {
                volumes::files_put(session, volumes::TODAY_WORKOUT, &data)
            })?;
            let reply = console.command("WORKOUT LOAD", REPLY_SECONDS)?;
            if reply.status != "OK" {
                return Err(format!("WORKOUT LOAD: {} {}", reply.status, reply.data));
            }
            if !workout::read_back(workout::sent_name(&data), &reply.data) {
                return Err(format!(
                    "VANA did not read {}: {}",
                    workout::kept(&data),
                    reply.data
                ));
            }
            entry["today"] = json!(reply.data);
            println!("{entry}");
            Ok(ExitCode::SUCCESS)
        }
        "screenshot" => {
            let scale: u32 = args.take_value("scale")?.map_or(Ok(1), |s| {
                s.parse()
                    .ok()
                    .filter(|s| (1..=4).contains(s))
                    .ok_or("--scale is 1..4")
            })?;
            let presses: Vec<u8> = args
                .take_values("press")?
                .iter()
                .map(|b| harness::button(b))
                .collect::<Result<_>>()?;
            let settle = args.take_value("settle-ms")?.map_or(Ok(500), |ms| {
                ms.parse().map_err(|_| "--settle-ms is whole milliseconds")
            })?;
            let words = args.rest()?;
            let (evidence, _) = paths.evidence("screenshots")?;
            let output = match words.as_slice() {
                [] => evidence.with_extension("png"),
                [path] => std::path::absolute(path).map_err(|e| e.to_string())?,
                _ => return Err("screenshot takes one PNG path".into()),
            };
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            let shot = harness::Harness::open(&resolve, &evidence).and_then(|mut harness| {
                harness::screenshot(
                    &mut harness,
                    &output,
                    scale,
                    &presses,
                    Duration::from_millis(settle),
                )
            });
            report(&paths.root, shot, &evidence)
        }
        "latency" => {
            let button =
                harness::button(&args.take_value("press")?.unwrap_or("bottom-left".into()))?;
            let count: u32 = args.take_value("count")?.map_or(Ok(20), |n| {
                n.parse()
                    .ok()
                    .filter(|n| (1..=200).contains(n))
                    .ok_or("--count is 1..200")
            })?;
            let setup: Vec<u8> = args
                .take_values("setup")?
                .iter()
                .map(|b| harness::button(b))
                .collect::<Result<_>>()?;
            let idle = args.seconds("idle-s")?.unwrap_or(Duration::from_secs(5));
            let seed = args
                .take_value("seed")?
                .map_or(Ok(crate::nanos() as u64 | 1), |s| {
                    s.parse().map_err(|_| "--seed is a whole number")
                })?;
            args.done()?;
            let (evidence, _) = paths.evidence("latency")?;
            let measured = harness::Harness::open(&resolve, &evidence).and_then(|mut harness| {
                harness::latency(&mut harness, button, count, &setup, idle, seed)
            });
            report(&paths.root, measured, &evidence)
        }
        "harness" => {
            let file = args.take_value("scenario")?;
            let output = args.take_value("output")?;
            let words = args.rest()?;
            let scenario = match (words.as_slice(), file) {
                ([run], Some(file)) if run == "run" => serde_json::from_str(&std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?).map_err(|e| format!("{file}: {e}"))?,
                ([run, name], None) if run == "run" => scenario::recipe(name).ok_or(format!("no recipe {name}: input-screen or frames"))?,
                _ => return Err("usage: cargo dev harness run [input-screen|frames] [--scenario FILE] [--output DIR]".into()),
            };
            scenario::preflight(&scenario)?;
            let output = match output {
                Some(output) => {
                    let output = PathBuf::from(output);
                    private_dir(&output)?;
                    output
                }
                None => paths.evidence("harness/runs")?.0,
            };
            let mut harness = harness::Harness::open(&resolve, &output)?;
            let mut report = scenario::run(&mut harness, &scenario, &output);
            report["report"] = json!(shown(&paths.root, &output.join("report.json")));
            println!("{report}");
            Ok(if report["status"] == "pass" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        "devices" => {
            if !args.take_flag("check") {
                return Err("usage: cargo dev devices --check".into());
            }
            args.done()?;
            let manifest = firmware_build::select(&paths.root.join("devices"), device)
                .map_err(|e| e.to_string())?;
            let (directory, _) = paths.evidence("devices")?;
            let mut console = Console::open(&resolve()?, &directory.join("usb.log"))?;
            let reply = console.command("FITTED", REPLY_SECONDS)?;
            if reply.status != "OK" {
                return Err(format!("FITTED answered {} {}", reply.status, reply.data));
            }
            println!("FITTED {}", reply.data);
            let problems = crate::fitted::compare(&manifest, &reply.fields());
            for problem in &problems {
                eprintln!("mismatch: {problem}");
            }
            if problems.is_empty() {
                println!("The unit matches devices/{}/device.toml.", manifest.name());
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::FAILURE)
            }
        }
        _ => unreachable!("{op} is listed in OPS"),
    }
}

/// A path inside the checkout as the checkout names it: evidence made on a
/// device host comes back to the same place here.
fn shown(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Where a copy-only pull leaves its result for the judge on the machine that asked.
const LAST_PULL: &str = ".local/traces/last-pull.json";

/// `trace pull [FILE] [--json] [--copy-only]`: copy a trace from STORE, then
/// judge it here with the build that recorded it. On a device host only the
/// copy runs there; the judging runs here against this machine's archived builds.
pub fn trace_pull(paths: &Paths, mut args: Args, port: Option<String>) -> Result<ExitCode> {
    let as_json = args.take_flag("json");
    let copy_only = args.take_flag("copy-only");
    let words = args.rest()?;
    let name = match words.as_slice() {
        [pull] if pull == "pull" => None,
        [pull, name] if pull == "pull" => Some(name.clone()),
        _ => return Err("usage: cargo dev trace pull [FILE] [--json] [--copy-only]".into()),
    };
    let last = paths.root.join(LAST_PULL);
    let _ = std::fs::remove_file(&last);
    let copied = if crate::remote::host().is_some()
        && port.is_none()
        && !std::env::var("CYCLING_PORT").is_ok_and(|port| !port.is_empty())
    {
        let mut remote = vec!["pull".to_owned()];
        remote.extend(name);
        remote.push("--copy-only".into());
        let code = crate::remote::run(paths, "trace", &remote)?;
        std::fs::read_to_string(&last)
            .map_err(|_| {
                format!("the device host copied no trace back ({code:?}); its error is above")
            })
            .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|e| e.to_string()))
            .and_then(|pulled| came_back(paths, pulled))
    } else {
        copy_trace(paths, name.as_deref(), port)
    };
    let mut result = match copied {
        Ok(result) => result,
        Err(error) if as_json => json!({"error": error}),
        Err(error) => return Err(error),
    };
    if copy_only {
        std::fs::write(&last, result.to_string())
            .map_err(|e| format!("{}: {e}", last.display()))?;
        eprintln!("{}", result);
        return Ok(ExitCode::SUCCESS);
    }
    if result.get("error").is_none() {
        if let Some(problems) = volumes::lost(&result) {
            result["error"] = json!(problems);
        }
        if let Err(error) = crate::twin::judge(&paths.root, &mut result) {
            result["error"] = json!(error);
        }
    }
    if !as_json && result["faithful"]["ok"] == false {
        eprintln!("a recording bug: {}", result["faithful"]["ended"]);
    }
    print(&result);
    if !as_json && let Some(marks) = result.get("marks") {
        eprintln!("{}", crate::twin::marks_text(marks));
    }
    Ok(if result.get("error").is_some() {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

/// The pulled trace here must be the one the host copied: its length and digest.
fn came_back(paths: &Paths, pulled: Value) -> Result<Value> {
    let path = paths
        .root
        .join(pulled["path"].as_str().ok_or("the pull names no path")?);
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let digest = crate::layout::hex(&<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    if Some(bytes.len() as u64) != pulled["bytes"].as_u64()
        || Some(digest.as_str()) != pulled["sha256"].as_str()
    {
        return Err(format!(
            "{} here is not the trace the device host pulled; its copy did not come back",
            path.display()
        ));
    }
    Ok(pulled)
}

fn copy_trace(paths: &Paths, name: Option<&str>, port: Option<String>) -> Result<Value> {
    let lock = DeviceLock::acquire(paths)?;
    let (directory, _) = paths.evidence("volumes")?;
    let mut console = Console::open(
        &lock.port(port.as_deref(), paths)?,
        &directory.join("usb.log"),
    )?;
    let started = std::time::Instant::now();
    let traces = paths.root.join(".local/traces");
    let (mut result, spent) = transfer::with(console.transfer()?, |session| {
        volumes::trace_pull(session, name, &traces)
    })?;
    let path = PathBuf::from(result["path"].as_str().unwrap());
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let digest = crate::layout::hex(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
    result["path"] = json!(shown(&paths.root, &path));
    result["sha256"] = json!(digest);
    let mut session = spent;
    session["s"] = json!((started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0);
    result["timing"] = json!({"trace_session": session});
    Ok(result)
}

fn report(root: &Path, result: Result<Value>, evidence: &Path) -> Result<ExitCode> {
    let (mut value, code) = match result {
        Ok(value) => {
            let code = if value["status"] == "pass" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
            (value, code)
        }
        Err(error) => (json!({"status": "fail", "error": error}), ExitCode::FAILURE),
    };
    value["evidence"] = json!(shown(root, evidence));
    if let Some(path) = value["path"].as_str() {
        value["path"] = json!(shown(root, Path::new(path)));
    }
    println!("{value}");
    Ok(code)
}

pub(crate) fn private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn workout_bytes(path: &str) -> Result<Vec<u8>> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let workout: Value = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
    workout::encode(&workout)
}

fn volume_op(
    paths: &Paths,
    op: &str,
    mut args: Args,
    resolve: &dyn Fn() -> Result<Port>,
) -> Result<ExitCode> {
    let (op, verb) = match op {
        "terrain-write" | "terrain-verify" => (op.to_owned(), String::new()),
        _ => {
            let mut words = std::mem::take(&mut args.words);
            if words.is_empty() {
                return Err(format!("cargo dev {op} needs a verb: see cargo dev help"));
            }
            let verb = words.remove(0);
            args.words = words;
            if op == "volumes" && matches!(verb.as_str(), "terrain-write" | "terrain-verify") {
                (verb, String::new())
            } else {
                (op.to_owned(), verb)
            }
        }
    };
    let line = match (op.as_str(), verb.as_str()) {
        ("volumes", "init") => Some("VOLUME INIT"),
        ("store", "format") => {
            confirmed(&mut args, "store format")?;
            Some("STORE FORMAT CONFIRM")
        }
        _ => None,
    };
    let terrain = matches!(op.as_str(), "terrain-write" | "terrain-verify");
    let tag = if op == "terrain-write" {
        Some(args.take_value("tag")?.ok_or("terrain-write needs --tag")?)
    } else {
        None
    };
    let (verify, restart, force) = (
        args.take_flag("verify"),
        args.take_flag("restart"),
        args.take_flag("force"),
    );
    let format = op == "files" && verb == "format";
    if format {
        confirmed(&mut args, "files format")?;
    }
    let words = args.rest()?;
    // Hash a pack before the session opens, so its idle timeout cannot expire meanwhile.
    let pack = if terrain {
        let [file] = words.as_slice() else {
            return Err(format!("{op} takes the pack file"));
        };
        let path = PathBuf::from(file);
        let digest = volumes::digest_file(&path)?;
        Some((path, digest))
    } else {
        None
    };
    let (directory, _) = paths.evidence("volumes")?;
    let mut console = Console::open(&resolve()?, &directory.join("usb.log"))?;
    if let Some(command) = line {
        let reply = console.command(command, REPLY_SECONDS)?;
        if reply.status != "OK" {
            return Err(format!("{command}: {} {}", reply.status, reply.data));
        }
        print(&json!({"status": reply.data}));
        return Ok(ExitCode::SUCCESS);
    }
    let arguments = |count: usize| -> Result<&[String]> {
        if words.len() == count {
            Ok(&words)
        } else {
            Err(format!("{op} {verb} takes {count} argument(s)"))
        }
    };
    let mut today = false;
    let mut result = match (op.as_str(), verb.as_str()) {
        ("volumes", "inspect") => session(&mut console, volumes::inspect)?,
        ("terrain-write", _) => {
            let (path, digest) = pack.as_ref().unwrap();
            let write = volumes::TerrainWrite {
                path,
                tag: tag.as_deref().unwrap(),
                digest,
                resume: !restart,
                verify,
                force,
            };
            session(&mut console, |session| {
                volumes::terrain_write(session, &write)
            })?
        }
        ("terrain-verify", _) => {
            let (path, digest) = pack.as_ref().unwrap();
            session(&mut console, |session| {
                volumes::terrain_verify(session, path, digest)
            })?
        }
        ("files", "list") => session(&mut console, volumes::files_list)?,
        ("files", "put") => {
            let [name, path] = arguments(2)? else {
                unreachable!()
            };
            let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            today = name == volumes::TODAY_WORKOUT;
            session(&mut console, |session| {
                volumes::files_put(session, name, &data)
            })?
        }
        ("files", "get") => {
            let [name, path] = arguments(2)? else {
                unreachable!()
            };
            session(&mut console, |session| {
                volumes::files_get(session, name, Path::new(path))
            })?
        }
        ("files", "delete") => {
            let [name] = arguments(1)? else {
                unreachable!()
            };
            today = name == volumes::TODAY_WORKOUT;
            session(&mut console, |session| volumes::files_delete(session, name))?
        }
        ("files", "format") => {
            today = true;
            session(&mut console, volumes::files_format)?
        }
        ("store", "list") => {
            let directory = match words.as_slice() {
                [] => "",
                [directory] => directory.as_str(),
                _ => return Err("store list takes at most a directory".into()),
            };
            Value::Array(session(&mut console, |session| {
                volumes::store_list(session, directory)
            })?)
        }
        ("store", "get") => {
            let [name, path] = arguments(2)? else {
                unreachable!()
            };
            let mut pulled = session(&mut console, |session| {
                volumes::store_get(session, name, Path::new(path))
            })?;
            pulled["path"] = json!(path);
            pulled
        }
        ("store", "delete") => {
            let [name] = arguments(1)? else {
                unreachable!()
            };
            session(&mut console, |session| volumes::store_delete(session, name))?
        }
        _ => {
            return Err(format!(
                "cargo dev {op}: no verb {verb}; see cargo dev help"
            ));
        }
    };
    if today {
        reload_today(&mut console, &mut result)?;
    }
    print(&result);
    if let Some(problems) = volumes::lost(&result) {
        return Err(problems);
    }
    Ok(ExitCode::SUCCESS)
}
