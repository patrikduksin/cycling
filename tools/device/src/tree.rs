//! `cargo dev files`: the device's storage as one tree of paths.
//!
//! The areas stay apart on the device. Only this host side joins them, and
//! each path goes to the area that holds it:
//!
//! | Path | Area | ls | get | put | rm |
//! | --- | --- | --- | --- | --- | --- |
//! | none | all | the volume table, each area and the top level | | | |
//! | `rides/` | RIDES, the MMC ride log | its rides | the log as an export | | clear, after the device proves it holds `--export DIR` |
//! | `rides/ride-N.json`, `.gpx`, `.fit` | RIDES | | one ride's file | | |
//! | `internal/rides/…` | the internal flash journal | as `rides/` | as `rides/` | | as `rides/` |
//! | `terrain` | TERRAIN | the pack | | write, resumable; `--verify` | |
//! | any other name | FILES, or STORE when STORE holds it | its entries | a file | FILES only | a file |
//!
//! A name is looked up on the device: STORE's directories, such as
//! `traces/`, hold files the device appends to. FILES holds small files that
//! are replaced whole, such as `workouts/today.vw` and `rides/b3.workout`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{Value, json};

use crate::console::{Console, REPLY_SECONDS};
use crate::ops::shown;
use crate::rides::{self, Medium};
use crate::transfer::{self, Link, Op, Session, Status};
use crate::usb::DeviceLock;
use crate::{Args, Paths, Result, volumes};

pub const USAGE: &str =
    "  files [ls] [PATH]          the device's storage as one tree: no PATH lists the areas and the
                             top level; rides/ the MMC ride log, internal/rides/ the internal
                             journal, terrain the TERRAIN pack, any other name FILES or STORE
  files get PATH [LOCAL]     copy a file here (default .local/files/PATH); rides/ copies the log
                             as raw, JSON, GPX and FIT into a new LOCAL (.local/exports/<ns>);
                             rides/ride-N.fit takes --start-utc-ms MS, --from EXPORT reads an
                             earlier export instead of the device
  files put PATH LOCAL       write LOCAL as a FILES name, read back; put terrain FILE writes
                             the pack, resumable (--tag T for a new pack, --verify, --restart,
                             --force)
  files rm PATH              delete a FILES or STORE file; rm rides/ --export DIR clears the
                             log once the device proves it holds exactly that export";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RideFile {
    Json,
    Gpx,
    Fit,
}

impl RideFile {
    fn extension(self) -> &'static str {
        match self {
            RideFile::Json => "json",
            RideFile::Gpx => "gpx",
            RideFile::Fit => "fit",
        }
    }
}

/// A path in the tree; a name's area is known only once the device answers.
#[derive(Debug, PartialEq)]
enum Place {
    Root,
    Terrain,
    Log(Medium),
    Ride {
        medium: Medium,
        id: u32,
        file: RideFile,
    },
    Name(String),
}

const LOGS: [(&str, Medium); 2] = [
    ("rides", Medium::Bulk),
    ("internal/rides", Medium::Internal),
];

fn log_path(medium: Medium) -> &'static str {
    match medium {
        Medium::Bulk => "rides/",
        Medium::Internal => "internal/rides/",
    }
}

/// The area a journal is in, as `ls` names it.
fn area(medium: Medium) -> &'static str {
    match medium {
        Medium::Bulk => "RIDES",
        Medium::Internal => "INTERNAL",
    }
}

fn place(path: &str) -> Result<Place> {
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return Ok(Place::Root);
    }
    if path == "terrain" {
        return Ok(Place::Terrain);
    }
    for (prefix, medium) in LOGS {
        let Some(rest) = path.strip_prefix(prefix) else {
            continue;
        };
        if rest.is_empty() || rest == "/" {
            return Ok(Place::Log(medium));
        }
        let Some(ride) = rest.strip_prefix("/ride-") else {
            continue;
        };
        let (id, extension) = ride.split_once('.').unwrap_or((ride, ""));
        let id = id
            .parse()
            .map_err(|_| format!("a ride is ride-N.json, .gpx or .fit: {path}"))?;
        let file = match extension {
            "json" => RideFile::Json,
            "gpx" => RideFile::Gpx,
            "fit" => RideFile::Fit,
            _ => return Err(format!("a ride is ride-N.json, .gpx or .fit: {path}")),
        };
        return Ok(Place::Ride { medium, id, file });
    }
    Ok(Place::Name(path.to_owned()))
}

/// Why `verb` has no meaning at `place`.
fn refusal(verb: &str, place: &Place) -> String {
    match (verb, place) {
        (_, Place::Root) => "the top of the tree is a directory: ls it".into(),
        ("ls", Place::Ride { medium, .. }) => format!("ls {} lists the rides", log_path(*medium)),
        ("put", Place::Log(_) | Place::Ride { .. }) => {
            "the ride log is written only by the recorder on the device".into()
        }
        ("rm", Place::Ride { medium, .. }) => format!(
            "the ride log clears only as a whole: rm {0} --export DIR, with DIR from get {0}",
            log_path(*medium)
        ),
        ("get", Place::Terrain) => "the transfer session cannot read the terrain pack back: \
             put terrain FILE --verify compares it with FILE on the device"
            .into(),
        ("rm", Place::Terrain) => {
            "TERRAIN holds one pack and has no delete: put terrain FILE replaces it".into()
        }
        (_, Place::Name(name)) if name.ends_with('/') => {
            format!("{verb} takes a file and {name} is a directory: ls it")
        }
        _ => format!("{verb} has no meaning for this path"),
    }
}

/// The flags `files` takes; each applies to one verb and place.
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

    /// Refuse a flag that `allowed` does not name.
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

fn print(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap());
}

pub fn run(
    paths: &Paths,
    mut args: Args,
    port: Option<String>,
    device: Option<&str>,
) -> Result<ExitCode> {
    let flags = Flags::take(&mut args)?;
    let words = args.rest()?;
    let (verb, rest) = match words.split_first() {
        None => ("ls", &[][..]),
        Some((verb, rest)) => (verb.as_str(), rest),
    };
    if !matches!(verb, "ls" | "get" | "put" | "rm") {
        return Err(format!("the verbs are ls, get, put and rm, not {verb}"));
    }
    let (path, local) = match rest {
        [] => ("", None),
        [path] => (path.as_str(), None),
        [path, local] => (path.as_str(), Some(PathBuf::from(local))),
        _ => {
            return Err(format!(
                "{verb} takes a device path and at most one local path"
            ));
        }
    };
    let place = place(path)?;
    let usage = format!("{verb} {path}");
    if local.is_some() && matches!(verb, "ls" | "rm") {
        return Err(format!("{verb} takes one path"));
    }
    if let (Some(from), "get", Place::Log(_) | Place::Ride { .. }) = (&flags.from, verb, &place) {
        flags.only(&["from", "start-utc-ms"], &usage)?;
        return from_export(paths, &place, from, local, flags.start_utc_ms, device);
    }
    let lock = DeviceLock::acquire(paths)?;
    let (evidence, _) = paths.evidence("volumes")?;
    let mut device_files = Files {
        paths,
        console: Console::open(
            &lock.port(port.as_deref(), paths)?,
            &evidence.join("usb.log"),
        )?,
        evidence,
        device,
    };
    let result = match (verb, place) {
        ("ls", place) if !matches!(place, Place::Ride { .. }) => {
            flags.only(&[], &usage)?;
            device_files.ls(&place)?
        }
        ("get", Place::Log(medium)) => {
            flags.only(&[], &usage)?;
            device_files.get_log(medium, local)?
        }
        ("get", Place::Ride { medium, id, file }) => {
            flags.only(&["start-utc-ms"], &usage)?;
            let local = local.unwrap_or_else(|| default_local(paths, path));
            device_files.get_ride(medium, id, file, &local, flags.start_utc_ms)?
        }
        ("get", Place::Name(name)) if !name.ends_with('/') => {
            flags.only(&[], &usage)?;
            let local = local.unwrap_or_else(|| default_local(paths, &name));
            device_files.get_name(&name, &local)?
        }
        ("put", Place::Terrain) => {
            flags.only(&["tag", "verify", "restart", "force"], &usage)?;
            let local = local.ok_or("put terrain takes the pack file")?;
            device_files.put_terrain(&local, &flags)?
        }
        ("put", Place::Name(name)) if !name.ends_with('/') => {
            flags.only(&[], &usage)?;
            let local = local.ok_or(format!("put {name} takes the local file to write"))?;
            device_files.put_name(&name, &local)?
        }
        ("rm", Place::Log(medium)) => {
            flags.only(&["export"], &usage)?;
            let export = flags.export.ok_or(format!(
                "rm {0} needs --export DIR, a get {0} the device must first prove it holds exactly",
                log_path(medium)
            ))?;
            device_files.clear(medium, &export)?
        }
        ("rm", Place::Name(name)) if !name.ends_with('/') => {
            flags.only(&[], &usage)?;
            device_files.rm_name(&name)?
        }
        (verb, place) => return Err(refusal(verb, &place)),
    };
    print(&result);
    if let Some(problems) = volumes::lost(&result) {
        return Err(problems);
    }
    Ok(ExitCode::SUCCESS)
}

/// Where a get with no local path writes: the device path under `.local/files/`.
fn default_local(paths: &Paths, path: &str) -> PathBuf {
    paths
        .root
        .join(".local/files")
        .join(path.trim_start_matches('/'))
}

/// A get of the ride log or one ride from an export on this machine.
fn from_export(
    paths: &Paths,
    place: &Place,
    export: &Path,
    local: Option<PathBuf>,
    start_utc_ms: Option<u64>,
    device: Option<&str>,
) -> Result<ExitCode> {
    match *place {
        Place::Log(_) => {
            if local.is_some() {
                return Err("get rides/ --from EXPORT writes the FIT files into EXPORT".into());
            }
            print(&rides::write_fit(
                &paths.root,
                export,
                start_utc_ms,
                device,
            )?);
            eprintln!("FIT files are listed in {}/fit.json", export.display());
        }
        Place::Ride { medium, id, file } => {
            let path = format!("{}ride-{id}.{}", log_path(medium), file.extension());
            let local = local.unwrap_or_else(|| default_local(paths, &path));
            print(&ride_file(
                paths,
                export,
                id,
                file,
                &local,
                start_utc_ms,
                device,
            )?);
        }
        _ => unreachable!("only a ride place reads an export"),
    }
    Ok(ExitCode::SUCCESS)
}

/// Copy ride `id`'s `file` from `export` to `local`, converting it to FIT first if asked.
fn ride_file(
    paths: &Paths,
    export: &Path,
    id: u32,
    file: RideFile,
    local: &Path,
    start_utc_ms: Option<u64>,
    device: Option<&str>,
) -> Result<Value> {
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(export.join("manifest.json"))
            .map_err(|e| format!("{}: {e}", export.display()))?,
    )
    .map_err(|e| e.to_string())?;
    let ride = manifest["rides"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|ride| ride["ride_id"] == id)
        .ok_or(format!("the journal holds no ride {id}"))?;
    let name = match file {
        RideFile::Json => format!("ride-{id}.json"),
        RideFile::Gpx => ride["gpx"].as_str().map(str::to_owned).ok_or(format!(
            "ride {id} has no GPX: {}",
            ride["gpx_error"].as_str().unwrap_or("none was written")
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
    let mut result = ride.clone();
    result["path"] = json!(shown(&paths.root, local));
    Ok(result)
}

struct Files<'p> {
    paths: &'p Paths,
    console: Console,
    evidence: PathBuf,
    device: Option<&'p str>,
}

/// Where a name lives on the device.
enum Held {
    Files,
    Store,
}

impl Files<'_> {
    fn session<'c, T>(
        &'c mut self,
        work: impl FnOnce(&mut Session<crate::console::UsbLink<'c>>) -> Result<T>,
    ) -> Result<T> {
        Ok(transfer::with(self.console.transfer()?, work)?.0)
    }

    fn ls(&mut self, place: &Place) -> Result<Value> {
        match place {
            Place::Root => self.ls_root(),
            Place::Terrain => {
                let inspected = self.session(volumes::inspect)?;
                Ok(json!([entry("terrain", "TERRAIN", &inspected["terrain"])]))
            }
            Place::Log(medium) => self.ls_log(*medium),
            Place::Name(name) => {
                let (files, store) = self.session(names)?;
                let listed = |name: &str| {
                    let mut entries = children(name, "FILES", &files);
                    entries.extend(children(name, "STORE", &store));
                    entries
                };
                let mut entries = listed(name);
                if entries.is_empty() && !name.ends_with('/') {
                    entries = listed(&format!("{name}/"));
                }
                if entries.is_empty() && !name.ends_with('/') {
                    return Err(format!("nothing on the device is named {name}"));
                }
                Ok(Value::Array(entries))
            }
            Place::Ride { .. } => unreachable!("ls of a ride is refused"),
        }
    }

    /// The volume table and each area, with the top level of the tree as `entries`.
    fn ls_root(&mut self) -> Result<Value> {
        let (mut result, files, store) = self.session(|session| {
            let inspected = volumes::inspect(session)?;
            let (files, store) = names(session)?;
            Ok((inspected, files, store))
        })?;
        let mut entries = Vec::new();
        for (path, medium) in LOGS {
            let journal = match rides::info(&mut self.console, medium) {
                Ok(info) => info.json(),
                Err(error) => json!({"status": error}),
            };
            entries.push(entry(&format!("{path}/"), area(medium), &journal));
        }
        entries.push(entry("terrain", "TERRAIN", &result["terrain"]));
        entries.extend(children("", "FILES", &files));
        entries.extend(children("", "STORE", &store));
        result["entries"] = Value::Array(entries);
        Ok(result)
    }

    /// The rides of a journal: read whole into a scratch export, then listed.
    fn ls_log(&mut self, medium: Medium) -> Result<Value> {
        let scratch = self.evidence.join("export");
        std::fs::create_dir(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let summary = rides::export(&mut self.console, &scratch, medium);
        let _ = std::fs::remove_dir_all(&scratch);
        let log = log_path(medium);
        let mut entries: Vec<Value> = summary?["rides"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|ride| {
                let id = &ride["ride_id"];
                let mut files = vec![format!("{log}ride-{id}.json")];
                if ride["gpx"].is_string() {
                    files.push(format!("{log}ride-{id}.gpx"));
                }
                files.push(format!("{log}ride-{id}.fit"));
                let mut listed = ride.clone();
                listed["path"] = json!(format!("{log}ride-{id}"));
                listed["area"] = json!(area(medium));
                listed["files"] = json!(files);
                if let Some(object) = listed.as_object_mut() {
                    object.remove("gpx");
                }
                listed
            })
            .collect();
        if medium == Medium::Bulk {
            let (files, _) = self.session(names)?;
            entries.extend(children(log, "FILES", &files));
        }
        Ok(Value::Array(entries))
    }

    /// The export lands in `local`, a new directory, and stays there for `rm`.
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
        crate::ops::private_dir(&output)?;
        let summary = rides::export(&mut self.console, &output, medium)?;
        let fits = rides::write_fit(&self.paths.root, &output, None, self.device)?;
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
        kept["fit_count"] = json!(fits.as_array().map_or(0, |fits| {
            fits.iter().filter(|fit| fit["fit"].is_string()).count()
        }));
        kept["path"] = json!(shown(&self.paths.root, &output));
        eprintln!(
            "Rides and their files are listed in {}/manifest.json and fit.json",
            shown(&self.paths.root, &output)
        );
        Ok(kept)
    }

    fn get_ride(
        &mut self,
        medium: Medium,
        id: u32,
        file: RideFile,
        local: &Path,
        start_utc_ms: Option<u64>,
    ) -> Result<Value> {
        let scratch = self.evidence.join("export");
        std::fs::create_dir(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let got = rides::export(&mut self.console, &scratch, medium).and_then(|_| {
            ride_file(
                self.paths,
                &scratch,
                id,
                file,
                local,
                start_utc_ms,
                self.device,
            )
        });
        let _ = std::fs::remove_dir_all(&scratch);
        got
    }

    fn held(session: &mut Session<impl Link>, name: &str) -> Result<Option<Held>> {
        let (files, store) = names(session)?;
        let has = |list: &[Value]| list.iter().any(|entry| entry["name"] == name);
        Ok(if has(&files) {
            Some(Held::Files)
        } else if has(&store) {
            Some(Held::Store)
        } else {
            None
        })
    }

    fn get_name(&mut self, name: &str, local: &Path) -> Result<Value> {
        let mut result = self.session(|session| match Files::held(session, name)? {
            Some(Held::Files) => volumes::files_get(session, name, local),
            Some(Held::Store) => volumes::store_get(session, name, local),
            None => Err(format!("nothing on the device is named {name}")),
        })?;
        result["path"] = json!(shown(&self.paths.root, local));
        Ok(result)
    }

    fn put_name(&mut self, name: &str, local: &Path) -> Result<Value> {
        let data = std::fs::read(local).map_err(|e| format!("{}: {e}", local.display()))?;
        let mut result = self.session(|session| {
            let (_, store) = names(session)?;
            let top = name.split_once('/').map_or(name, |(top, _)| top);
            if store.iter().any(|entry| {
                let held = entry["name"].as_str().unwrap_or("");
                held == name || held.starts_with(&format!("{top}/"))
            }) {
                return Err(format!(
                    "STORE holds {top}: the device appends to its files, and the host only reads and deletes them"
                ));
            }
            volumes::files_put(session, name, &data)
        })?;
        if name == volumes::TODAY_WORKOUT {
            self.reload_today(&mut result)?;
        }
        Ok(result)
    }

    fn put_terrain(&mut self, local: &Path, flags: &Flags) -> Result<Value> {
        // Hash the pack before the session opens, so its idle timeout cannot expire meanwhile.
        let digest = volumes::digest_file(local)?;
        let write = volumes::TerrainWrite {
            path: local,
            tag: flags.tag.as_deref(),
            digest: &digest,
            resume: !flags.restart,
            verify: flags.verify,
            force: flags.force,
        };
        self.session(|session| volumes::terrain_write(session, &write))
    }

    fn rm_name(&mut self, name: &str) -> Result<Value> {
        let mut result = self.session(|session| match Files::held(session, name)? {
            Some(Held::Files) => volumes::files_delete(session, name),
            Some(Held::Store) => volumes::store_delete(session, name),
            None => Err(format!("nothing on the device is named {name}")),
        })?;
        if name == volumes::TODAY_WORKOUT {
            self.reload_today(&mut result)?;
        }
        Ok(result)
    }

    /// Clear the journal once the device proved, on this console, that it holds `export`.
    fn clear(&mut self, medium: Medium, export: &Path) -> Result<Value> {
        let export = rides::ExportOnDisk::read(export)?;
        if export.medium() != medium {
            return Err(format!(
                "that export is of the {} journal, not {}",
                export.medium().name(),
                log_path(medium)
            ));
        }
        let verified = rides::verify(&mut self.console, &export)?;
        let summary = rides::clear(verified)?;
        let kept = self.evidence.join("summary.json");
        std::fs::write(&kept, serde_json::to_string_pretty(&summary).unwrap())
            .map_err(|e| format!("{}: {e}", kept.display()))?;
        Ok(summary)
    }

    fn reload_today(&mut self, result: &mut Value) -> Result<()> {
        let reply = self.console.command("WORKOUT LOAD", REPLY_SECONDS)?;
        result["today"] = json!(format!("{} {}", reply.status, reply.data).trim_end());
        Ok(())
    }
}

/// Every FILES and STORE file; an area that is not ready holds none.
fn names(session: &mut Session<impl Link>) -> Result<(Vec<Value>, Vec<Value>)> {
    let unready = [Status::UNINITIALIZED, Status::FOREIGN, Status::CORRUPT];
    let ready = |session: &mut Session<_>, op| -> Result<bool> {
        Ok(session.call(op, 0, 0, &[], &unready)?.status == Status::OK)
    };
    let files = if ready(session, Op::FilesStatus)? {
        match volumes::files_list(session)? {
            Value::Array(files) => files,
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let store = if ready(session, Op::StoreStatus)? {
        volumes::store_list(session, "")?
    } else {
        Vec::new()
    };
    Ok((files, store))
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

/// What `area`'s `list` holds directly under the directory `prefix` (or the
/// exact name `prefix`): its files, and each subdirectory once with a count.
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
