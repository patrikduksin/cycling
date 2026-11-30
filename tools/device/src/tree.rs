use std::path::{Path, PathBuf};
use std::process::ExitCode;

use firmware_services::trace::spool::TRACES;
use serde_json::{Value, json};

use crate::console::{Console, REPLY_SECONDS};
use crate::ops::{self, shown};
use crate::rides::{self, Medium};
use crate::transfer::{Link, Op, Session, Status};
use crate::usb::DeviceLock;
use crate::{Args, Paths, Result, volumes};

pub const USAGE: &str =
    "  files [ls] [PATH]          the device's storage as one tree: no PATH lists the areas and the
                             top level; rides/ the MMC ride log, internal/rides/ the internal
                             journal, terrain the TERRAIN pack, traces/ STORE, any other name FILES
  files get PATH [LOCAL]     copy a file here (default .local/files/PATH); rides/ copies the log
                             as raw, JSON and GPX into a new LOCAL (.local/exports/<ns>);
                             rides/ride-N.fit takes --start-utc-ms MS; --from EXPORT reads an
                             earlier export here, and get rides/ --from EXPORT adds its FIT files
  files put PATH LOCAL       write LOCAL as a FILES name, read back; put terrain FILE writes
                             the pack, resumable (--tag T for a new pack, --restart, --force);
                             put terrain FILE --verify compares it and writes nothing
  files rm PATH              delete a FILES or STORE file; rm rides/ --export DIR clears the
                             log once the device proves it holds exactly that export";

/// STORE's fixed directories. The device appends to their files; the host
/// only lists, reads and deletes them. Every other name is a FILES name.
const STORE_DIRS: [&str; 1] = [TRACES];

fn in_store(name: &str) -> bool {
    STORE_DIRS
        .iter()
        .any(|dir| name.starts_with(dir) || dir.strip_suffix('/') == Some(name))
}

const LOGS: [Medium; 2] = [Medium::Bulk, Medium::Internal];

/// A ride log's directory in the tree and the area a listing names it by.
fn log(medium: Medium) -> (&'static str, &'static str) {
    match medium {
        Medium::Bulk => ("rides/", "RIDES"),
        Medium::Internal => ("internal/rides/", "INTERNAL"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RideFile {
    Json,
    Gpx,
    Fit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Ride {
    medium: Medium,
    id: u32,
    file: RideFile,
}

impl Ride {
    fn path(self) -> String {
        let extension = match self.file {
            RideFile::Json => "json",
            RideFile::Gpx => "gpx",
            RideFile::Fit => "fit",
        };
        format!("{}ride-{}.{extension}", log(self.medium).0, self.id)
    }
}

#[derive(Debug, PartialEq)]
enum Place {
    Root,
    Terrain,
    Log(Medium),
    Ride(Ride),
    Name(String),
}

fn place(path: &str) -> Result<Place> {
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return Ok(Place::Root);
    }
    if path == "terrain" {
        return Ok(Place::Terrain);
    }
    for medium in LOGS {
        let Some(rest) = path.strip_prefix(log(medium).0.trim_end_matches('/')) else {
            continue;
        };
        if rest.is_empty() || rest == "/" {
            return Ok(Place::Log(medium));
        }
        let Some(ride) = rest.strip_prefix("/ride-") else {
            continue;
        };
        let not_a_ride = || format!("a ride is ride-N.json, .gpx or .fit: {path}");
        let (id, extension) = ride.split_once('.').unwrap_or((ride, ""));
        let id = id.parse().map_err(|_| not_a_ride())?;
        let file = match extension {
            "json" => RideFile::Json,
            "gpx" => RideFile::Gpx,
            "fit" => RideFile::Fit,
            _ => return Err(not_a_ride()),
        };
        return Ok(Place::Ride(Ride { medium, id, file }));
    }
    Ok(Place::Name(path.to_owned()))
}

/// What one `files` command does, parsed and checked before the device opens.
#[derive(Debug, PartialEq)]
enum Action {
    /// Reads only an earlier export on this machine.
    Here(Here),
    Device(OnDevice),
}

#[derive(Debug, PartialEq)]
enum Here {
    /// `get <log>/ --from EXPORT`: every ride's FIT, into the export.
    Fit {
        medium: Medium,
        export: PathBuf,
        start_utc_ms: Option<u64>,
    },
    Ride {
        ride: Ride,
        export: PathBuf,
        local: PathBuf,
        start_utc_ms: Option<u64>,
    },
}

#[derive(Debug, PartialEq)]
enum OnDevice {
    LsRoot,
    LsTerrain,
    LsLog(Medium),
    LsName(String),
    GetLog {
        medium: Medium,
        local: Option<PathBuf>,
    },
    GetRide {
        ride: Ride,
        local: PathBuf,
        start_utc_ms: Option<u64>,
    },
    GetName {
        name: String,
        local: PathBuf,
    },
    PutTerrain {
        local: PathBuf,
        tag: Option<String>,
        restart: bool,
        force: bool,
    },
    VerifyTerrain {
        local: PathBuf,
    },
    PutName {
        name: String,
        local: PathBuf,
    },
    Clear {
        medium: Medium,
        export: PathBuf,
    },
    RmName {
        name: String,
    },
}

#[derive(Default)]
struct Flags {
    from: Option<PathBuf>,
    start_utc_ms: Option<u64>,
    export: Option<PathBuf>,
    tag: Option<String>,
    verify: bool,
    restart: bool,
    force: bool,
}

impl Flags {
    fn take(args: &mut Args) -> Result<Flags> {
        Ok(Flags {
            from: args.take_value("from")?.map(PathBuf::from),
            start_utc_ms: args
                .take_value("start-utc-ms")?
                .map(|ms| {
                    ms.parse()
                        .map_err(|_| "--start-utc-ms is whole milliseconds")
                })
                .transpose()?,
            export: args.take_value("export")?.map(PathBuf::from),
            tag: args.take_value("tag")?,
            verify: args.take_flag("verify"),
            restart: args.take_flag("restart"),
            force: args.take_flag("force"),
        })
    }

    fn only(&self, allowed: &[&str], usage: &str) -> Result<()> {
        let given = [
            ("from", self.from.is_some()),
            ("start-utc-ms", self.start_utc_ms.is_some()),
            ("export", self.export.is_some()),
            ("tag", self.tag.is_some()),
            ("verify", self.verify),
            ("restart", self.restart),
            ("force", self.force),
        ];
        match given
            .iter()
            .find(|(name, set)| *set && !allowed.contains(name))
        {
            Some((name, _)) => Err(format!("--{name} does not apply to {usage}")),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verb {
    Ls,
    Get,
    Put,
    Rm,
}

fn action(root: &Path, mut args: Args) -> Result<Action> {
    let flags = Flags::take(&mut args)?;
    let words = args.rest()?;
    let (verb, rest) = match words.split_first() {
        None => ("ls", &[][..]),
        Some((verb, rest)) => (verb.as_str(), rest),
    };
    let word = verb;
    let verb = match verb {
        "ls" => Verb::Ls,
        "get" => Verb::Get,
        "put" => Verb::Put,
        "rm" => Verb::Rm,
        _ => return Err(format!("the verbs are ls, get, put and rm, not {verb}")),
    };
    let (path, local) = match rest {
        [] => ("", None),
        [path] => (path.as_str(), None),
        [path, local] if matches!(verb, Verb::Get | Verb::Put) => {
            (path.as_str(), Some(PathBuf::from(local)))
        }
        [_, _] => return Err(format!("{word} takes one path")),
        _ => {
            return Err(format!(
                "{word} takes a device path and at most one local path"
            ));
        }
    };
    let usage = format!("{word} {path}");
    let only = |allowed: &[&str]| flags.only(allowed, &usage);
    let default_local = |path: &str| root.join(".local/files").join(path);
    let device = match (verb, place(path)?) {
        (Verb::Ls, Place::Ride(ride)) => {
            return Err(format!("ls {} lists the rides", log(ride.medium).0));
        }
        (Verb::Ls, Place::Root) => only(&[]).map(|()| OnDevice::LsRoot)?,
        (Verb::Ls, Place::Terrain) => only(&[]).map(|()| OnDevice::LsTerrain)?,
        (Verb::Ls, Place::Log(medium)) => only(&[]).map(|()| OnDevice::LsLog(medium))?,
        (Verb::Ls, Place::Name(name)) => only(&[]).map(|()| OnDevice::LsName(name))?,
        (Verb::Get | Verb::Put | Verb::Rm, Place::Root) => {
            return Err("the top of the tree is a directory: ls it".into());
        }
        (_, Place::Name(name)) if name.ends_with('/') => {
            return Err(format!(
                "{word} takes a file and {name} is a directory: ls it"
            ));
        }
        (Verb::Get, Place::Log(medium)) => match flags.from.clone() {
            Some(export) => {
                only(&["from", "start-utc-ms"])?;
                if local.is_some() {
                    return Err(format!(
                        "get {} --from EXPORT writes the FIT files into EXPORT",
                        log(medium).0
                    ));
                }
                return Ok(Action::Here(Here::Fit {
                    medium,
                    export,
                    start_utc_ms: flags.start_utc_ms,
                }));
            }
            None => {
                only(&[])?;
                OnDevice::GetLog { medium, local }
            }
        },
        (Verb::Get, Place::Ride(ride)) => {
            only(&["from", "start-utc-ms"])?;
            let local = local.unwrap_or_else(|| default_local(&ride.path()));
            let start_utc_ms = flags.start_utc_ms;
            match flags.from.clone() {
                Some(export) => {
                    return Ok(Action::Here(Here::Ride {
                        ride,
                        export,
                        local,
                        start_utc_ms,
                    }));
                }
                None => OnDevice::GetRide {
                    ride,
                    local,
                    start_utc_ms,
                },
            }
        }
        (Verb::Get, Place::Name(name)) => {
            only(&[])?;
            let local = local.unwrap_or_else(|| default_local(&name));
            OnDevice::GetName { name, local }
        }
        (Verb::Get, Place::Terrain) => {
            return Err("the transfer session cannot read the terrain pack back: \
                 put terrain FILE --verify compares it with FILE on the device"
                .into());
        }
        (Verb::Put, Place::Terrain) => {
            let local = local.ok_or("put terrain takes the pack file")?;
            if flags.verify {
                only(&["verify"]).map_err(|why| {
                    format!(
                        "{why}: --verify writes nothing, and a write is put terrain FILE --tag T"
                    )
                })?;
                OnDevice::VerifyTerrain { local }
            } else {
                only(&["tag", "restart", "force"])?;
                OnDevice::PutTerrain {
                    local,
                    tag: flags.tag.clone(),
                    restart: flags.restart,
                    force: flags.force,
                }
            }
        }
        (Verb::Put, Place::Log(_) | Place::Ride(_)) => {
            return Err("the ride log is written only by the recorder on the device".into());
        }
        (Verb::Put, Place::Name(name)) => {
            only(&[])?;
            if in_store(&name) {
                return Err(format!(
                    "{name} is in STORE: the device appends to its files, and the host only reads and deletes them"
                ));
            }
            let local = local.ok_or(format!("put {name} takes the local file to write"))?;
            OnDevice::PutName { name, local }
        }
        (Verb::Rm, Place::Log(medium)) => {
            only(&["export"])?;
            let export = flags.export.clone().ok_or(format!(
                "rm {0} needs --export DIR from get {0}: the device must first prove it holds exactly that export",
                log(medium).0
            ))?;
            OnDevice::Clear { medium, export }
        }
        (Verb::Rm, Place::Ride(ride)) => {
            return Err(format!(
                "the ride log clears only as a whole: rm {0} --export DIR, with DIR from get {0}",
                log(ride.medium).0
            ));
        }
        (Verb::Rm, Place::Terrain) => {
            return Err(
                "TERRAIN holds one pack and has no delete: put terrain FILE replaces it".into(),
            );
        }
        (Verb::Rm, Place::Name(name)) => {
            only(&[])?;
            OnDevice::RmName { name }
        }
    };
    Ok(Action::Device(device))
}

/// A FIT `get` through the device host: the host only exports the log, and
/// this machine, which can build the converter, makes the FIT from it. The
/// first argument list is the host's export, the second the local FIT run.
pub fn fit_through_host(root: &Path, args: &[String]) -> Option<(Vec<String>, Vec<String>)> {
    let mut parsed = Args {
        words: args.to_vec(),
    };
    parsed.take_value("device").ok()?;
    parsed.take_value("port").ok()?;
    let Ok(Action::Device(OnDevice::GetRide {
        ride: Ride {
            medium,
            file: RideFile::Fit,
            ..
        },
        ..
    })) = action(root, parsed)
    else {
        return None;
    };
    let export = root
        .join(format!(".local/exports/{}", crate::nanos()))
        .display()
        .to_string();
    let mut fit = args.to_vec();
    fit.extend(["--from".to_owned(), export.clone()]);
    Some((vec!["get".into(), log(medium).0.into(), export], fit))
}

fn print(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap());
}

pub fn run(
    paths: &Paths,
    args: Args,
    port: Option<String>,
    device: Option<&str>,
) -> Result<ExitCode> {
    let result = match action(&paths.root, args)? {
        Action::Here(here) => from_export(paths, here, device)?,
        Action::Device(action) => {
            let lock = DeviceLock::acquire(paths)?;
            let (evidence, _) = paths.evidence("volumes")?;
            let mut files = Files {
                paths,
                console: Console::open(
                    &lock.port(port.as_deref(), paths)?,
                    &evidence.join("usb.log"),
                )?,
                evidence,
                device,
            };
            files.run(action)?
        }
    };
    print(&result);
    if let Some(problems) = volumes::lost(&result) {
        return Err(problems);
    }
    Ok(ExitCode::SUCCESS)
}

/// Check that `export` is an export of `medium`'s log.
fn export_of(export: &Path, medium: Medium) -> Result<()> {
    let held = rides::ExportOnDisk::read(export)?.medium();
    if held != medium {
        return Err(format!(
            "{} is an export of the {} journal, not {}",
            export.display(),
            held.name(),
            log(medium).0
        ));
    }
    Ok(())
}

fn from_export(paths: &Paths, here: Here, device: Option<&str>) -> Result<Value> {
    match here {
        Here::Fit {
            medium,
            export,
            start_utc_ms,
        } => {
            export_of(&export, medium)?;
            let fits = rides::write_fit(&paths.root, &export, start_utc_ms, device)?;
            eprintln!("FIT files are listed in {}/fit.json", export.display());
            Ok(fits)
        }
        Here::Ride {
            ride,
            export,
            local,
            start_utc_ms,
        } => {
            export_of(&export, ride.medium)?;
            ride_file(paths, &export, ride, &local, start_utc_ms, device)
        }
    }
}

fn ride_file(
    paths: &Paths,
    export: &Path,
    ride: Ride,
    local: &Path,
    start_utc_ms: Option<u64>,
    device: Option<&str>,
) -> Result<Value> {
    let id = ride.id;
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(export.join("manifest.json"))
            .map_err(|e| format!("{}: {e}", export.display()))?,
    )
    .map_err(|e| e.to_string())?;
    let listed = manifest["rides"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|listed| listed["ride_id"] == id)
        .ok_or(format!("the journal holds no ride {id}"))?;
    let name = match ride.file {
        RideFile::Json => format!("ride-{id}.json"),
        RideFile::Gpx => listed["gpx"].as_str().map(str::to_owned).ok_or(format!(
            "ride {id} has no GPX: {}",
            listed["gpx_error"].as_str().unwrap_or("none was written")
        ))?,
        RideFile::Fit => {
            let fits = rides::write_fit(&paths.root, export, start_utc_ms, device)?;
            let fit = fits
                .as_array()
                .into_iter()
                .flatten()
                .find(|fit| fit["ride_id"] == id)
                .ok_or(format!("ride {id} has no FIT"))?;
            fit["fit"].as_str().map(str::to_owned).ok_or(format!(
                "ride {id} has no FIT: {}",
                fit["fit_error"].as_str().unwrap_or("none was written")
            ))?
        }
    };
    if let Some(parent) = local.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::copy(export.join(&name), local).map_err(|e| format!("{name}: {e}"))?;
    let mut result = listed.clone();
    result["path"] = json!(shown(&paths.root, local));
    Ok(result)
}

struct Files<'p> {
    paths: &'p Paths,
    console: Console,
    evidence: PathBuf,
    device: Option<&'p str>,
}

impl Files<'_> {
    fn run(&mut self, action: OnDevice) -> Result<Value> {
        match action {
            OnDevice::LsRoot => self.ls_root(),
            OnDevice::LsTerrain => {
                let inspected = ops::session(&mut self.console, volumes::inspect)?;
                Ok(json!([entry("terrain", "TERRAIN", &inspected["terrain"])]))
            }
            OnDevice::LsLog(medium) => self.ls_log(medium),
            OnDevice::LsName(name) => self.ls_name(&name),
            OnDevice::GetLog { medium, local } => self.get_log(medium, local),
            OnDevice::GetRide {
                ride,
                local,
                start_utc_ms,
            } => self.get_ride(ride, &local, start_utc_ms),
            OnDevice::GetName { name, local } => {
                let mut result = ops::session(&mut self.console, |session| {
                    if in_store(&name) {
                        volumes::store_get(session, &name, &local)
                    } else {
                        volumes::files_get(session, &name, &local)
                    }
                })?;
                result["path"] = json!(shown(&self.paths.root, &local));
                Ok(result)
            }
            OnDevice::PutTerrain {
                local,
                tag,
                restart,
                force,
            } => {
                let digest = volumes::digest_file(&local)?;
                let write = volumes::TerrainWrite {
                    path: &local,
                    tag: tag.as_deref(),
                    digest: &digest,
                    resume: !restart,
                    force,
                };
                ops::session(&mut self.console, |session| {
                    volumes::terrain_write(session, &write)
                })
            }
            OnDevice::VerifyTerrain { local } => {
                let digest = volumes::digest_file(&local)?;
                ops::session(&mut self.console, |session| {
                    volumes::terrain_verify(session, &local, &digest)
                })
            }
            OnDevice::PutName { name, local } => {
                let data =
                    std::fs::read(&local).map_err(|e| format!("{}: {e}", local.display()))?;
                let mut result = ops::session(&mut self.console, |session| {
                    volumes::files_put(session, &name, &data)
                })?;
                self.reload_today(&name, &mut result)?;
                Ok(result)
            }
            OnDevice::Clear { medium, export } => self.clear(medium, &export),
            OnDevice::RmName { name } => {
                let mut result = ops::session(&mut self.console, |session| {
                    if in_store(&name) {
                        volumes::store_delete(session, &name)
                    } else {
                        volumes::files_delete(session, &name)
                    }
                })?;
                self.reload_today(&name, &mut result)?;
                Ok(result)
            }
        }
    }

    fn ls_root(&mut self) -> Result<Value> {
        let (mut result, files, store) = ops::session(&mut self.console, |session| {
            let inspected = volumes::inspect(session)?;
            let files = files_if_ready(session)?;
            let store = if ready(session, Op::StoreStatus)? {
                volumes::store_list(session, "")?
            } else {
                Vec::new()
            };
            Ok((inspected, files, store))
        })?;
        let mut entries = Vec::new();
        for medium in LOGS {
            let journal = match rides::info(&mut self.console, medium) {
                Ok(info) => info.json(),
                Err(error) => json!({"status": error}),
            };
            let (path, area) = log(medium);
            entries.push(entry(path, area, &journal));
        }
        entries.push(entry("terrain", "TERRAIN", &result["terrain"]));
        entries.extend(children("", "FILES", &files));
        entries.extend(children("", "STORE", &store));
        result["entries"] = Value::Array(entries);
        Ok(result)
    }

    /// A STORE or FILES name: an uninitialized, foreign or corrupt volume fails the listing.
    fn ls_name(&mut self, name: &str) -> Result<Value> {
        let (area, held) = if in_store(name) {
            (
                "STORE",
                ops::session(&mut self.console, |session| {
                    volumes::store_list(session, "")
                })?,
            )
        } else {
            ("FILES", ops::session(&mut self.console, files_listed)?)
        };
        let mut entries = children(name, area, &held);
        if entries.is_empty() && !name.ends_with('/') {
            entries = children(&format!("{name}/"), area, &held);
            if entries.is_empty() {
                return Err(format!("{area} holds nothing named {name}"));
            }
        }
        Ok(Value::Array(entries))
    }

    fn ls_log(&mut self, medium: Medium) -> Result<Value> {
        let scratch = self.evidence.join("export");
        std::fs::create_dir(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let summary = rides::export(&mut self.console, &scratch, medium);
        let _ = std::fs::remove_dir_all(&scratch);
        let (path, area) = log(medium);
        let mut entries: Vec<Value> = summary?["rides"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|ride| {
                let id = &ride["ride_id"];
                let mut files = vec![format!("{path}ride-{id}.json")];
                if ride["gpx"].is_string() {
                    files.push(format!("{path}ride-{id}.gpx"));
                }
                files.push(format!("{path}ride-{id}.fit"));
                let mut listed = ride.clone();
                listed["path"] = json!(format!("{path}ride-{id}"));
                listed["area"] = json!(area);
                listed["files"] = json!(files);
                if let Some(object) = listed.as_object_mut() {
                    object.remove("gpx");
                }
                listed
            })
            .collect();
        if medium == Medium::Bulk {
            let files = ops::session(&mut self.console, files_if_ready)?;
            entries.extend(children(path, "FILES", &files));
        }
        Ok(Value::Array(entries))
    }

    fn get_log(&mut self, medium: Medium, local: Option<PathBuf>) -> Result<Value> {
        let output = match local {
            Some(local) => std::path::absolute(&local).map_err(|e| e.to_string())?,
            None => self
                .paths
                .root
                .join(format!(".local/exports/{}", crate::nanos())),
        };
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        ops::private_dir(&output)?;
        let summary = rides::export(&mut self.console, &output, medium)?;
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
        kept["path"] = json!(shown(&self.paths.root, &output));
        eprintln!(
            "Rides and their files are listed in {}/manifest.json",
            shown(&self.paths.root, &output)
        );
        Ok(kept)
    }

    fn get_ride(&mut self, ride: Ride, local: &Path, start_utc_ms: Option<u64>) -> Result<Value> {
        let scratch = self.evidence.join("export");
        std::fs::create_dir(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let got = rides::export(&mut self.console, &scratch, ride.medium)
            .and_then(|_| ride_file(self.paths, &scratch, ride, local, start_utc_ms, self.device));
        let _ = std::fs::remove_dir_all(&scratch);
        got
    }

    fn clear(&mut self, medium: Medium, export: &Path) -> Result<Value> {
        export_of(export, medium)?;
        let export = rides::ExportOnDisk::read(export)?;
        let verified = rides::verify(&mut self.console, &export)?;
        let summary = rides::clear(verified)?;
        let kept = self.evidence.join("summary.json");
        std::fs::write(&kept, serde_json::to_string_pretty(&summary).unwrap())
            .map_err(|e| format!("{}: {e}", kept.display()))?;
        Ok(summary)
    }

    /// VANA reloads today's workout after its file changes.
    fn reload_today(&mut self, name: &str, result: &mut Value) -> Result<()> {
        if name != volumes::TODAY_WORKOUT {
            return Ok(());
        }
        let reply = self.console.command("WORKOUT LOAD", REPLY_SECONDS)?;
        result["today"] = json!(format!("{} {}", reply.status, reply.data).trim_end());
        Ok(())
    }
}

fn ready(session: &mut Session<impl Link>, op: Op) -> Result<bool> {
    let unready = [Status::UNINITIALIZED, Status::FOREIGN, Status::CORRUPT];
    Ok(session.call(op, 0, 0, &[], &unready)?.status == Status::OK)
}

fn files_listed(session: &mut Session<impl Link>) -> Result<Vec<Value>> {
    match volumes::files_list(session)? {
        Value::Array(files) => Ok(files),
        _ => Ok(Vec::new()),
    }
}

/// FILES' names, or none while FILES is not ready: for listings that show
/// FILES beside another area.
fn files_if_ready(session: &mut Session<impl Link>) -> Result<Vec<Value>> {
    if ready(session, Op::FilesStatus)? {
        files_listed(session)
    } else {
        Ok(Vec::new())
    }
}

fn entry(path: &str, area: &str, detail: &Value) -> Value {
    let mut entry = json!({"path": path, "area": area});
    if let Value::Object(fields) = detail {
        for (key, value) in fields {
            entry[key] = value.clone();
        }
    }
    entry
}

fn children(prefix: &str, area: &str, list: &[Value]) -> Vec<Value> {
    let mut entries: Vec<Value> = Vec::new();
    for listed in list {
        let name = listed["name"].as_str().unwrap_or("");
        let directory = match name.strip_prefix(prefix) {
            Some("") => None,
            Some(rest) if prefix.is_empty() || prefix.ends_with('/') => {
                rest.split_once('/').map(|(directory, _)| directory)
            }
            _ => continue,
        };
        match directory {
            Some(directory) => {
                let path = format!("{prefix}{directory}/");
                match entries.iter_mut().find(|entry| entry["path"] == path) {
                    Some(entry) => entry["files"] = json!(entry["files"].as_u64().unwrap_or(0) + 1),
                    None => entries.push(json!({"path": path, "area": area, "files": 1})),
                }
            }
            None => {
                let mut file = entry(name, area, listed);
                if let Some(object) = file.as_object_mut() {
                    object.remove("name");
                }
                entries.push(file);
            }
        }
    }
    entries
}

#[cfg(test)]
mod tests;
