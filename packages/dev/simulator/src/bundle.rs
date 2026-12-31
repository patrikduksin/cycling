use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const FORMAT: u32 = 2;
const MANIFEST: &str = "bundle.json";
const TRACE: &str = "trace";
const COURSE: &str = "course.trace";
const PACK: &str = "pack";
const TREE: &str = "tree/";
const REBUILD_LIMIT: Duration = Duration::from_secs(1800);
pub const RUN_LIMIT: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Run {
    Replay {
        to_ms: u64,
    },
    Fuzz {
        #[serde(serialize_with = "hex", deserialize_with = "unhex")]
        seed: u64,
        course: bool,
        /// The fuzzer's profile checked `debug_assert!`s, which a rebuild
        /// must check too to meet the same finding.
        debug_assertions: bool,
    },
}

fn hex<S: Serializer>(seed: &u64, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&format!("{seed:#018x}"))
}

fn unhex<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    text.strip_prefix("0x")
        .and_then(|digits| u64::from_str_radix(digits, 16).ok())
        .ok_or_else(|| serde::de::Error::custom(format!("seed {text:?} is not 0x and hex")))
}

/// What the run must show to reproduce the failure.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Expect {
    Faithful,
    /// The replay's first divergence, by kind name.
    Diverged {
        kind: String,
        at_ms: u64,
        detail: String,
    },
    /// A fuzz finding, with the first line of its detail: a panic's message
    /// and location, or what the check saw.
    Found {
        check: String,
        at: String,
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PackId {
    sha256: String,
    length: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    format: u32,
    build: String,
    listing: String,
    pack: Option<PackId>,
    run: Run,
    expect: Expect,
}

pub struct Bundle<'a> {
    pub out: &'a Path,
    pub trace: &'a Path,
    pub build: &'a str,
    pub run: Run,
    pub expect: Expect,
    pub course: Option<&'a Path>,
    pub pack: Option<&'a Path>,
}

/// What became of a bundle a tool wrote on its own.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Bundled {
    Written(PathBuf),
    Failed(String),
}

impl fmt::Display for Bundled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Written(path) => write!(f, "bundle {}", path.display()),
            Self::Failed(why) => write!(f, "no bundle: {why}"),
        }
    }
}

type Result<T> = std::result::Result<T, String>;

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

impl Bundle<'_> {
    pub fn write(&self) -> Bundled {
        match checkout().and_then(|root| self.write_from(&root)) {
            Ok(path) => Bundled::Written(path),
            Err(why) => Bundled::Failed(why),
        }
    }

    fn write_from(&self, root: &Path) -> Result<PathBuf> {
        if let Run::Fuzz { course, .. } = self.run
            && course != self.course.is_some()
        {
            return Err("a fuzz run rode a course exactly when the bundle holds one".into());
        }
        let (listing, tree) = built_tree(root, self.build)?;
        let pack = self.pack.map(pack_id).transpose()?;
        let manifest = Manifest {
            format: FORMAT,
            build: self.build.into(),
            listing,
            pack,
            run: self.run.clone(),
            expect: self.expect.clone(),
        };
        let out = std::path::absolute(self.out).map_err(io(self.out))?;
        let dir = out.parent().ok_or("the bundle needs a directory")?;
        std::fs::create_dir_all(dir).map_err(io(dir))?;
        let staging = dir.join(format!(".bundle-{}-{}", std::process::id(), nanos()));
        let written = (|| {
            let file = std::fs::File::create(&staging).map_err(io(&staging))?;
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut tar = tar::Builder::new(gz);
            let text = serde_json::to_vec_pretty(&manifest).expect("a manifest serializes");
            append(&mut tar, MANIFEST, &text, 0o644)?;
            for (path, name) in [
                (Some(self.trace), TRACE),
                (self.course, COURSE),
                (self.pack, PACK),
            ] {
                if let Some(path) = path {
                    append(
                        &mut tar,
                        name,
                        &std::fs::read(path).map_err(io(path))?,
                        0o644,
                    )?;
                }
            }
            add_tree(&mut tar, root, &tree)?;
            tar.into_inner()
                .and_then(|gz| gz.finish())
                .and_then(|file| file.sync_all())
                .map_err(io(&staging))?;
            std::fs::rename(&staging, &out).map_err(io(&out))
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&staging);
        }
        written.map(|()| out)
    }
}

fn append<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    name: &str,
    data: &[u8],
    mode: u32,
) -> Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(mode);
    header.set_entry_type(tar::EntryType::Regular);
    tar.append_data(&mut header, name, data)
        .map_err(|error| format!("{name}: {error}"))
}

pub fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

pub fn checkout() -> Result<PathBuf> {
    git(Path::new("."), &["rev-parse", "--show-toplevel"], None)
        .map(PathBuf::from)
        .map_err(|_| {
            "run it inside a checkout: a bundle holds the recording build's sources".into()
        })
}

pub fn bundles_dir(root: &Path) -> PathBuf {
    firmware_build::main_checkout(root).join(".local/bundles")
}

fn git(root: &Path, args: &[&str], index: Option<&Path>) -> Result<String> {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let out = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("git: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn built_tree(root: &Path, build: &str) -> Result<(String, String)> {
    let archived = firmware_build::builds_dir(root).join(build);
    let not_here =
        |_| format!("build {build} is not archived here; bundle it on the machine that built it");
    let listing = std::fs::read_to_string(archived.join("listing")).map_err(not_here)?;
    let commit = std::fs::read_to_string(archived.join("commit")).map_err(not_here)?;
    let index =
        std::env::temp_dir().join(format!("bundle-index-{}-{}", std::process::id(), nanos()));
    let tree = (|| {
        git(root, &["read-tree", commit.trim()], Some(&index))?;
        let patch = archived.join("diff.patch");
        if patch.exists() {
            let patch = patch.display().to_string();
            git(
                root,
                &["apply", "--cached", "--binary", &patch],
                Some(&index),
            )?;
        }
        git(root, &["write-tree"], Some(&index))
    })();
    let _ = std::fs::remove_file(&index);
    Ok((listing, tree?))
}

fn file_sha256(path: &Path) -> Result<(String, u64)> {
    let mut file = std::fs::File::open(path).map_err(io(path))?;
    let mut digest = Sha256::new();
    let mut chunk = vec![0; 1 << 16];
    let mut length = 0;
    loop {
        let read = file.read(&mut chunk).map_err(io(path))?;
        if read == 0 {
            return Ok((hex_bytes(&digest.finalize()), length));
        }
        digest.update(&chunk[..read]);
        length += read as u64;
    }
}

fn pack_id(path: &Path) -> Result<PackId> {
    file_sha256(path).map(|(sha256, length)| PackId { sha256, length })
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The tree's objects as they are: `git archive` would apply export-ignore
/// and export-subst attributes.
fn add_tree<W: std::io::Write>(tar: &mut tar::Builder<W>, root: &Path, tree: &str) -> Result<()> {
    let listed = Command::new("git")
        .current_dir(root)
        .args(["ls-tree", "-r", "-z", tree])
        .output()
        .map_err(|error| format!("git ls-tree: {error}"))?;
    if !listed.status.success() {
        return Err(format!("git ls-tree {tree} failed"));
    }
    let mut batch = Command::new("git")
        .current_dir(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("git cat-file: {error}"))?;
    let mut ask = batch.stdin.take().expect("piped");
    let mut objects = BufReader::new(batch.stdout.take().expect("piped"));
    let mut entries = Vec::new();
    for entry in listed.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let text = String::from_utf8_lossy(entry);
        let (meta, path) = text.split_once('\t').ok_or("git ls-tree printed no path")?;
        let mut fields = meta.split(' ');
        let (mode, kind, id) = (fields.next(), fields.next(), fields.next());
        let (Some(mode), Some("blob"), Some(id)) = (mode, kind, id) else {
            return Err(format!(
                "{path} is a {}; a bundle holds files and symlinks only",
                kind.unwrap_or("?")
            ));
        };
        entries.push((mode.to_owned(), id.to_owned(), path.to_owned()));
    }
    for (mode, id, path) in entries {
        writeln!(ask, "{id}").map_err(|error| format!("git cat-file: {error}"))?;
        ask.flush()
            .map_err(|error| format!("git cat-file: {error}"))?;
        let mut line = String::new();
        objects
            .read_line(&mut line)
            .map_err(|error| format!("git cat-file: {error}"))?;
        let size: usize = line
            .split_whitespace()
            .nth(2)
            .and_then(|size| size.parse().ok())
            .ok_or_else(|| format!("git cat-file said {line:?} for {path}"))?;
        let mut data = vec![0; size + 1];
        objects
            .read_exact(&mut data)
            .map_err(|error| format!("git cat-file: {error}"))?;
        data.pop();
        let name = format!("{TREE}{path}");
        if mode == "120000" {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            let target = String::from_utf8(data)
                .map_err(|_| format!("{path} links to a name that is not UTF-8"))?;
            tar.append_link(&mut header, &name, target)
                .map_err(|error| format!("{path}: {error}"))?;
        } else {
            append(
                tar,
                &name,
                &data,
                if mode == "100755" { 0o755 } else { 0o644 },
            )?;
        }
    }
    drop(ask);
    match batch.wait() {
        Ok(status) if status.success() => Ok(()),
        _ => Err(format!("git cat-file of {tree} failed")),
    }
}

pub fn finished(
    mut command: Command,
    limit: Duration,
    what: &str,
) -> Result<(ExitStatus, Vec<u8>)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{what} did not start: {error}"))?;
    let mut stdout = child.stdout.take().expect("piped");
    let read = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stdout.read_to_end(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{what} did not finish within {} s",
                    limit.as_secs_f64()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => return Err(format!("{what}: {error}")),
        }
    };
    Ok((status, read.join().unwrap_or_default()))
}

fn replay_json(
    tool: &Path,
    trace: &Path,
    to_ms: u64,
    out: &Path,
    cwd: &Path,
    packs: Option<&Path>,
) -> Result<serde_json::Value> {
    let mut command = Command::new(tool);
    command.current_dir(cwd).arg("replay").arg(trace);
    command.args(["--from", "0", "--to", &format!("{to_ms}ms"), "--every"]);
    command.arg(format!("{}ms", to_ms.max(1)));
    command
        .arg("--out")
        .arg(out)
        .args(["--json", "--no-bundle"]);
    if let Some(packs) = packs {
        command.env("CYCLING_TERRAIN_PACKS", packs);
    }
    let (status, stdout) = finished(
        command,
        RUN_LIMIT,
        &format!("the replay of {}", trace.display()),
    )?;
    let doc: serde_json::Value = serde_json::from_slice(&stdout)
        .map_err(|_| format!("the replay printed no JSON ({status})"))?;
    if let Some(error) = doc.get("error") {
        return Err(format!(
            "the replay failed: {}",
            error.as_str().unwrap_or_default()
        ));
    }
    Ok(doc)
}

fn parted(doc: &serde_json::Value) -> Result<Expect> {
    if doc["mode"] != "faithful" {
        return Err(format!(
            "this build replays it in {} mode ({}), so it cannot say what a faithful replay shows",
            doc["mode"].as_str().unwrap_or("no"),
            doc["why"].as_str().unwrap_or_default()
        ));
    }
    let first = &doc["parted"];
    if first.is_null() {
        return Ok(Expect::Faithful);
    }
    Ok(Expect::Diverged {
        kind: first["kind"].as_str().unwrap_or_default().into(),
        at_ms: first["at_ms"].as_u64().unwrap_or_default(),
        detail: first["detail"].as_str().unwrap_or_default().into(),
    })
}

pub fn bundle_trace(
    tool: &Path,
    trace: &Path,
    build: &str,
    end_ms: u64,
    pack: Option<&Path>,
    out: Option<&Path>,
) -> Result<PathBuf> {
    let root = checkout()?;
    let scratch =
        std::env::temp_dir().join(format!("bundle-replay-{}-{}", std::process::id(), nanos()));
    let doc = replay_json(tool, trace, end_ms, &scratch.join("replay"), &root, None);
    let _ = std::fs::remove_dir_all(&scratch);
    let expect = parted(&doc?).map_err(|why| {
        format!("{why}; bundle it from a checkout whose build matches the trace's")
    })?;
    let stem = trace.file_stem().unwrap_or_default().to_string_lossy();
    let default = bundles_dir(&root).join(format!("{stem}-{}.bundle", &build[..12]));
    let bundle = Bundle {
        out: out.unwrap_or(&default),
        trace,
        build,
        run: Run::Replay { to_ms: end_ms },
        expect,
        course: None,
        pack,
    };
    bundle.write_from(&root)
}

#[derive(Debug, Serialize)]
pub struct Ran {
    pub verdict: &'static str,
    pub expect: Expect,
    pub got: Option<Expect>,
    pub build: String,
    pub rebuilt_s: Option<f64>,
    pub run_s: f64,
    pub output: PathBuf,
}

impl fmt::Display for Ran {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rebuilt = match self.rebuilt_s {
            Some(seconds) => format!("rebuilt in {seconds:.1}s"),
            None => "cached".into(),
        };
        writeln!(
            f,
            "{}: build {} ({rebuilt}), ran in {:.1}s",
            self.verdict,
            &self.build[..12],
            self.run_s
        )?;
        writeln!(f, "  expect {}", json(&self.expect))?;
        if self.verdict != "reproduced" {
            writeln!(f, "  got    {}", json(&self.got))?;
        }
        write!(f, "  output {}", self.output.display())
    }
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("an outcome serializes")
}

fn within_tree(name: &Path) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.components() {
        match part {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(format!("{} leaves the bundle's tree", name.display())),
        }
    }
    Ok(out)
}

fn link_stays_inside(at: &Path, target: &Path) -> bool {
    let mut depth = at.components().count() as i64 - 1;
    for part in target.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => depth -= 1,
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

struct Unpacked {
    manifest: Manifest,
    tree: PathBuf,
    tool: PathBuf,
    run_dir: PathBuf,
    rebuilt_s: Option<f64>,
}

fn locked(path: &Path, limit: Duration, what: &str) -> Result<std::fs::File> {
    std::fs::create_dir_all(path.parent().unwrap()).map_err(io(path))?;
    let lock = std::fs::File::create(path).map_err(io(path))?;
    let started = Instant::now();
    while lock.try_lock().is_err() {
        if started.elapsed() > limit {
            return Err(format!(
                "{what} held {} for {} s",
                path.display(),
                limit.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(lock)
}

fn unpack(path: &Path, root: &Path) -> Result<Unpacked> {
    let cache = bundles_dir(root);
    let stem: String = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let run_dir = cache.join("out").join(format!("{stem}-{}", nanos()));
    let scratch = run_dir.join("tree");
    std::fs::create_dir_all(&scratch).map_err(io(&scratch))?;
    std::fs::create_dir_all(run_dir.join("packs")).map_err(io(&run_dir))?;
    let extracted = extract(path, &cache, &run_dir, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    let (manifest, entry, _lock) = extracted?;
    let (name, profile) = tool_for(&manifest.run);
    let tool = entry.join("bin").join(profile).join(name);
    let tree = entry.join("tree");
    let mut rebuilt_s = None;
    if !tool.is_file() {
        let started = Instant::now();
        build_tool(&tree, &manifest, &entry.join("target"), &tool)?;
        rebuilt_s = Some(started.elapsed().as_secs_f64());
    }
    Ok(Unpacked {
        manifest,
        tree,
        tool,
        run_dir,
        rebuilt_s,
    })
}

fn extract(
    path: &Path,
    cache: &Path,
    run_dir: &Path,
    scratch: &Path,
) -> Result<(Manifest, PathBuf, std::fs::File)> {
    let file = std::fs::File::open(path).map_err(io(path))?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut members = archive.entries().map_err(io(path))?;
    let not_a_bundle = || {
        format!(
            "{} does not start with {MANIFEST}; it is not a bundle",
            path.display()
        )
    };
    let mut first = members.next().ok_or_else(not_a_bundle)?.map_err(io(path))?;
    if first.path().map_err(io(path))?.as_os_str() != MANIFEST {
        return Err(not_a_bundle());
    }
    let mut text = Vec::new();
    first.read_to_end(&mut text).map_err(io(path))?;
    drop(first);
    let manifest = parse_manifest(&text)?;
    let mut cache_key = Sha256::new();
    let mut pack = None;
    let mut links = std::collections::HashSet::new();
    for member in members {
        let mut member = member.map_err(io(path))?;
        let name = member.path().map_err(io(path))?.into_owned();
        let text = name.to_string_lossy().into_owned();
        if let Some(relative) = text.strip_prefix(TREE) {
            let relative = within_tree(Path::new(relative))?;
            if let Some(link) = relative.ancestors().find(|part| links.contains(*part)) {
                return Err(format!(
                    "{text} goes through the symlink {}",
                    link.display()
                ));
            }
            let at = scratch.join(&relative);
            std::fs::create_dir_all(at.parent().unwrap()).map_err(io(&at))?;
            let mode = member.header().mode().map_err(io(path))?;
            let (kind, link, data) = match member.header().entry_type() {
                tar::EntryType::Symlink => {
                    let target = member
                        .link_name()
                        .map_err(io(path))?
                        .ok_or("a symlink names no target")?
                        .into_owned();
                    if !link_stays_inside(&relative, &target) {
                        return Err(format!("{relative:?} links out of the bundle's tree"));
                    }
                    std::os::unix::fs::symlink(&target, &at).map_err(io(&at))?;
                    links.insert(relative.clone());
                    ("link", target.to_string_lossy().into_owned(), String::new())
                }
                tar::EntryType::Regular => {
                    let mut data = Vec::new();
                    member.read_to_end(&mut data).map_err(io(path))?;
                    std::fs::File::create_new(&at)
                        .and_then(|mut file| std::io::Write::write_all(&mut file, &data))
                        .map_err(io(&at))?;
                    let mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
                    std::fs::set_permissions(
                        &at,
                        std::os::unix::fs::PermissionsExt::from_mode(mode),
                    )
                    .map_err(io(&at))?;
                    ("file", String::new(), hex_bytes(&Sha256::digest(&data)))
                }
                other => {
                    return Err(format!(
                        "{text} is a {other:?}; a bundle's tree holds files and symlinks"
                    ));
                }
            };
            for field in [text.as_str(), kind, &format!("{mode:o}"), &link, &data] {
                cache_key.update(field.as_bytes());
                cache_key.update([0]);
            }
        } else if text == PACK && manifest.pack.is_some() {
            let expected = manifest.pack.clone().unwrap();
            pack = Some(store_pack(&mut member, &cache.join("packs"), &expected)?);
        } else if text == TRACE || text == COURSE {
            let at = run_dir.join(&text);
            let mut out = std::fs::File::create(&at).map_err(io(&at))?;
            std::io::copy(&mut member, &mut out).map_err(io(&at))?;
        } else {
            return Err(format!(
                "{} holds {text}, which no bundle holds",
                path.display()
            ));
        }
    }
    if let Some(expected) = &manifest.pack {
        let stored =
            pack.ok_or_else(|| format!("{} names a pack and holds none", path.display()))?;
        let link = run_dir.join("packs").join(&expected.sha256);
        std::os::unix::fs::symlink(&stored, &link).map_err(io(&link))?;
    }
    let entry = cache.join("runs").join(format!(
        "{}-{}",
        manifest.build,
        hex_bytes(&cache_key.finalize())
    ));
    let tree = entry.join("tree");
    let lock = locked(
        &entry.join(".lock"),
        REBUILD_LIMIT,
        "another run of this bundle",
    )?;
    if !tree.is_dir() {
        commit_tree(scratch, &manifest)?;
        let built =
            firmware_build::built_from(scratch, &manifest.build, "HEAD").map_err(|e| e.0)?;
        if !built {
            return Err(format!(
                "the bundle's tree is not the sources of build {}",
                &manifest.build[..12]
            ));
        }
        std::fs::rename(scratch, &tree).map_err(io(&tree))?;
    }
    Ok((manifest, entry, lock))
}

fn parse_manifest(text: &[u8]) -> Result<Manifest> {
    let format = serde_json::from_slice::<serde_json::Value>(text)
        .map_err(|error| format!("{MANIFEST} is not JSON: {error}"))?["format"]
        .clone();
    if format != FORMAT {
        return Err(format!(
            "this bundle is format {format}; this checkout runs format {FORMAT}"
        ));
    }
    let manifest: Manifest =
        serde_json::from_slice(text).map_err(|error| format!("{MANIFEST}: {error}"))?;
    let is_hex = |text: &str, len| {
        text.len() == len
            && text
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    };
    if !is_hex(&manifest.build, 40) {
        return Err(format!(
            "{MANIFEST} names build {:?}, not 40 hex digits",
            manifest.build
        ));
    }
    if manifest
        .pack
        .as_ref()
        .is_some_and(|pack| !is_hex(&pack.sha256, 64))
    {
        return Err(format!("{MANIFEST}'s pack is not named by a SHA-256"));
    }
    if firmware_build::listing_name(&manifest.listing) != manifest.build {
        return Err(format!(
            "{MANIFEST}'s listing is not build {}'s",
            &manifest.build[..12]
        ));
    }
    Ok(manifest)
}

fn store_pack(member: &mut impl Read, packs: &Path, expected: &PackId) -> Result<PathBuf> {
    let stored = packs.join(&expected.sha256);
    if stored.is_file() {
        return Ok(stored);
    }
    std::fs::create_dir_all(packs).map_err(io(packs))?;
    let staging = packs.join(format!(".{}-{}", std::process::id(), nanos()));
    let kept = (|| {
        let mut file = std::fs::File::create(&staging).map_err(io(&staging))?;
        std::io::copy(member, &mut file).map_err(io(&staging))?;
        if pack_id(&staging)? != *expected {
            return Err("the bundle's pack is not the pack its manifest names".to_owned());
        }
        std::fs::rename(&staging, &stored).map_err(io(&stored))
    })();
    let _ = std::fs::remove_file(&staging);
    kept.map(|()| stored)
}

const COMMITTER: &[&str] = &[
    "-c",
    "user.name=cycling bundle",
    "-c",
    "user.email=bundle@cycling.invalid",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "core.hooksPath=/dev/null",
];

fn commit_tree(scratch: &Path, manifest: &Manifest) -> Result<()> {
    git(scratch, &["init", "-q", "-b", "main"], None)?;
    git(scratch, &["add", "-A", "--force"], None)?;
    let commit = [
        COMMITTER,
        &["commit", "-q", "--no-verify", "-m", &manifest.build],
    ]
    .concat();
    git(scratch, &commit, None)?;
    let listing = scratch
        .join(".local/builds")
        .join(&manifest.build)
        .join("listing");
    std::fs::create_dir_all(listing.parent().unwrap()).map_err(io(&listing))?;
    std::fs::write(&listing, &manifest.listing).map_err(io(&listing))
}

fn tool_for(run: &Run) -> (&'static str, &'static str) {
    match run {
        Run::Replay { .. } => ("trace", "tools"),
        Run::Fuzz {
            debug_assertions: true,
            ..
        } => ("fuzz", "dev"),
        Run::Fuzz { .. } => ("fuzz", "tools"),
    }
}

fn declared_features(tree: &Path, listing: &str) -> Result<Vec<String>> {
    let named: Vec<&str> = listing
        .lines()
        .find_map(|line| line.strip_prefix("features "))
        .unwrap_or_default()
        .split(',')
        .filter(|name| !name.is_empty())
        .collect();
    let simulator = git(tree, &["ls-files", "--", "*/simulator/Cargo.toml"], None)?;
    let manifest = tree.join(simulator);
    let text = std::fs::read_to_string(&manifest).map_err(io(&manifest))?;
    let parsed: toml::Table = text
        .parse()
        .map_err(|error| format!("{}: {error}", manifest.display()))?;
    let declared = parsed.get("features").and_then(toml::Value::as_table);
    Ok(declared
        .into_iter()
        .flat_map(|table| table.keys())
        .filter(|name| named.contains(&name.to_lowercase().replace('-', "_").as_str()))
        .cloned()
        .collect())
}

fn build_tool(tree: &Path, manifest: &Manifest, target: &Path, installed: &Path) -> Result<()> {
    let (name, profile) = tool_for(&manifest.run);
    let features = declared_features(tree, &manifest.listing)?;
    let here = std::env::var_os("IN_NIX_SHELL").is_some()
        && checkout()
            .ok()
            .and_then(|root| std::fs::read(root.join("flake.lock")).ok())
            .is_some_and(|lock| {
                std::fs::read(tree.join("flake.lock")).is_ok_and(|theirs| theirs == lock)
            });
    let mut command = if here {
        Command::new("cargo")
    } else {
        let mut nix = Command::new("nix");
        nix.arg("develop").arg(tree).args(["--command", "cargo"]);
        nix
    };
    for (variable, _) in std::env::vars().filter(|(name, _)| name.starts_with("CARGO_")) {
        command.env_remove(variable);
    }
    command.current_dir(tree).env("CARGO_TARGET_DIR", target);
    command.args([
        "build",
        "-q",
        "--profile",
        profile,
        "-p",
        "shell-simulator",
        "--locked",
    ]);
    command.args([
        "--no-default-features",
        "--bin",
        name,
        "--message-format=json-render-diagnostics",
    ]);
    if !features.is_empty() {
        command.args(["--features", &features.join(",")]);
    }
    eprintln!(
        "rebuilding the {name} tool of build {} (cached afterwards)",
        &manifest.build[..12]
    );
    let (status, stdout) = finished(
        command,
        REBUILD_LIMIT,
        &format!("the rebuild of the {name} tool"),
    )?;
    if !status.success() {
        return Err("the recording build did not rebuild; cargo said why on stderr".into());
    }
    let built = String::from_utf8_lossy(&stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|message| {
            message["reason"] == "compiler-artifact" && message["target"]["name"] == name
        })
        .and_then(|message| message["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| format!("cargo built no {name} binary"))?;
    if let Run::Fuzz { .. } = manifest.run {
        let said = Command::new(&built)
            .arg("--build-hash")
            .output()
            .map_err(io(&built))?;
        let said = String::from_utf8_lossy(&said.stdout).trim().to_owned();
        if said != manifest.build {
            return Err(format!(
                "the rebuilt {name} is build {}, not the bundled {}",
                &said[..said.len().min(12)],
                &manifest.build[..12]
            ));
        }
    }
    let dir = installed.parent().unwrap();
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    let staging = dir.join(format!(".{name}-{}", nanos()));
    std::fs::copy(&built, &staging).map_err(io(&staging))?;
    std::fs::rename(&staging, installed).map_err(io(installed))
}

fn finding(stdout: &str) -> Option<Expect> {
    let mut lines = stdout.lines();
    while let Some(line) = lines.next() {
        let Some(rest) = line.strip_prefix("FAIL seed=") else {
            continue;
        };
        let (_, rest) = rest.split_once(" check=")?;
        let (check, rest) = rest.rsplit_once(" at=")?;
        let (at, _) = rest.split_once(" t=")?;
        let detail = lines.next()?.strip_prefix("  ")?;
        return Some(Expect::Found {
            check: serde_json::from_str(check).ok()?,
            at: at.into(),
            detail: detail.into(),
        });
    }
    None
}

pub fn run(path: &Path) -> Result<Ran> {
    let root = checkout()?;
    let path = std::path::absolute(path).map_err(io(path))?;
    let unpacked = unpack(&path, &root)?;
    let (manifest, run_dir) = (&unpacked.manifest, &unpacked.run_dir);
    let packs = run_dir.join("packs");
    let started = Instant::now();
    let got = match &manifest.run {
        Run::Replay { to_ms } => {
            let doc = replay_json(
                &unpacked.tool,
                &run_dir.join(TRACE),
                *to_ms,
                &run_dir.join("replay"),
                &unpacked.tree,
                Some(&packs),
            )?;
            Some(parted(&doc).map_err(|why| format!("this rebuild is another build: {why}"))?)
        }
        Run::Fuzz { seed, course, .. } => {
            let mut command = Command::new(&unpacked.tool);
            command
                .current_dir(&unpacked.tree)
                .env("CYCLING_TERRAIN_PACKS", &packs);
            command.args(["--seed", &format!("{seed:#018x}")]);
            match course {
                true => command.arg("--corpus").arg(run_dir.join(COURSE)),
                false => command.arg("--no-corpus"),
            };
            let (status, stdout) = finished(command, RUN_LIMIT, "the fuzz session")?;
            match (status.code(), finding(&String::from_utf8_lossy(&stdout))) {
                (Some(0), _) => None,
                (Some(1), Some(found)) => Some(found),
                _ => {
                    return Err(format!(
                        "the fuzz session failed ({status}) without a finding"
                    ));
                }
            }
        }
    };
    Ok(Ran {
        verdict: if got.as_ref() == Some(&manifest.expect) {
            "reproduced"
        } else {
            "differs"
        },
        expect: manifest.expect.clone(),
        got,
        build: manifest.build.clone(),
        rebuilt_s: unpacked.rebuilt_s,
        run_s: started.elapsed().as_secs_f64(),
        output: run_dir.clone(),
    })
}

#[cfg(test)]
mod tests;
