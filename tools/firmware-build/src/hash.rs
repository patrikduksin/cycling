use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::Error;

const NAME_BYTES: usize = 20;
const BUILD_SOURCES: &str = "tools/simulator/build-sources";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The firmware: the whole tree, so any edit names a new build.
    Tree,
    /// The simulator: only the sources it compiles.
    Sources,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub name: String,
    /// What the scope hashed differs from HEAD's.
    pub dirty: bool,
}

/// Names the build of `root`'s working tree and archives its listing.
/// `toolchain` is what `rustc -vV` printed.
pub fn name_build(
    root: &Path,
    scope: Scope,
    features: &str,
    vana_features: &str,
    toolchain: &str,
) -> Result<Build, Error> {
    let listed = fs::read_to_string(root.join(BUILD_SOURCES))?;
    let paths: Vec<&str> = listed.split_whitespace().collect();
    let built = match scope {
        Scope::Tree => tree_hash(root, None)?,
        Scope::Sources => tree_hash(root, Some(&paths))?,
    };
    let mut lines = Vec::new();
    if scope == Scope::Tree {
        lines.push(format!("tree {built}"));
    }
    for (path, object) in sources(root, &built, &paths)? {
        lines.push(format!("source {path} {object}"));
    }
    lines.push(format!("features {}", feature_names(features)));
    lines.push(format!("vana-features {}", feature_names(vana_features)));
    lines.extend(toolchain.lines().map(|line| format!("toolchain {line}")));
    let listing: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let name = listing_name(&listing);
    let dirty = built != git(root, &["rev-parse", "HEAD^{tree}"], None)?;
    archive(root, &name, &listing, &built, dirty)?;
    Ok(Build { name, dirty })
}

pub fn listing_name(listing: &str) -> String {
    hex(&Sha256::digest(listing.as_bytes())[..NAME_BYTES])
}

/// Cargo's `CARGO_FEATURE_<name>` spelling, lowercased and sorted, so a list
/// cargo was given and the build scripts' variables name a feature alike.
fn feature_names(features: &str) -> String {
    let mut names: Vec<String> = features
        .split(',')
        .map(|name| name.trim().to_lowercase().replace('-', "_"))
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names.join(",")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn git(root: &Path, args: &[&str], index: Option<&Path>) -> Result<String, Error> {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let out = command
        .output()
        .map_err(|e| Error(format!("git {}: {e}", args.join(" "))))?;
    if !out.status.success() {
        refuse!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The primary checkout that owns this repository's git directory: linked
/// worktrees share its `.local`.
pub fn main_checkout(root: &Path) -> PathBuf {
    git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        None,
    )
    .ok()
    .and_then(|common| Path::new(&common).parent().map(Path::to_owned))
    .unwrap_or_else(|| root.to_owned())
}

/// The tree of the working copy, written from a copy of the index so the real
/// one is never touched. With `paths`, only those are staged: the rest of the
/// tree keeps what the index holds, and git never walks an untracked directory
/// outside them.
fn tree_hash(root: &Path, paths: Option<&[&str]>) -> Result<String, Error> {
    let index = PathBuf::from(git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        None,
    )?);
    let scratch = unique_dir(index.parent().unwrap_or(root), "tree-hash")?;
    let copy = scratch.join("index");
    let result = (|| {
        if index.exists() {
            // The copy keeps the stat cache, so only changed files are hashed,
            // and the index's own time, which git needs to tell an edit made in
            // the second the index was written.
            fs::copy(&index, &copy)?;
            let modified = fs::metadata(&index)?.modified()?;
            fs::File::options()
                .write(true)
                .open(&copy)?
                .set_modified(modified)?;
        }
        match paths {
            None => {
                git(root, &["add", "-A"], Some(&copy))?;
            }
            Some(paths) => {
                // `add` refuses a pathspec that matches nothing, so a listed path
                // that is gone from the disk is dropped from the copy instead.
                let (present, gone): (Vec<&str>, Vec<&str>) =
                    paths.iter().partition(|path| root.join(path).exists());
                if !present.is_empty() {
                    git(
                        root,
                        &[&["add", "-A", "--"], &present[..]].concat(),
                        Some(&copy),
                    )?;
                }
                if !gone.is_empty() {
                    let rm = ["rm", "-r", "-q", "--cached", "--ignore-unmatch", "--"];
                    git(root, &[&rm[..], &gone[..]].concat(), Some(&copy))?;
                }
            }
        }
        git(root, &["write-tree"], Some(&copy))
    })();
    let _ = fs::remove_dir_all(&scratch);
    result
}

fn unique_dir(parent: &Path, prefix: &str) -> Result<PathBuf, Error> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = parent.join(format!(".{prefix}.{}.{nanos}", std::process::id()));
    fs::create_dir(&dir)?;
    Ok(dir)
}

fn sources(root: &Path, tree: &str, paths: &[&str]) -> Result<Vec<(String, String)>, Error> {
    let mut args = vec!["ls-tree", tree, "--"];
    args.extend(paths);
    let out = git(root, &args, None)?;
    let ids: Vec<(&str, &str)> = out
        .lines()
        .filter_map(|line| {
            let (entry, path) = line.split_once('\t')?;
            Some((path, entry.split_whitespace().nth(2)?))
        })
        .collect();
    Ok(paths
        .iter()
        .filter_map(|path| {
            ids.iter()
                .find(|(listed, _)| listed == path)
                .map(|(_, id)| ((*path).to_owned(), (*id).to_owned()))
        })
        .collect())
}

fn archive(root: &Path, name: &str, listing: &str, built: &str, dirty: bool) -> Result<(), Error> {
    let builds = main_checkout(root).join(".local/builds");
    let archived = builds.join(name);
    if archived.is_dir() {
        return Ok(());
    }
    let commit = git(root, &["rev-parse", "HEAD"], None)?;
    fs::create_dir_all(&builds)?;
    let scratch = unique_dir(&builds, name)?;
    let result = (|| {
        fs::write(scratch.join("listing"), listing)?;
        fs::write(scratch.join("commit"), format!("{commit}\n"))?;
        if dirty {
            let patch = Command::new("git")
                .current_dir(root)
                .args(["diff", "--binary", &commit, built])
                .output()?;
            if !patch.status.success() {
                refuse!("git diff --binary {commit} {built} failed");
            }
            fs::write(scratch.join("diff.patch"), patch.stdout)?;
        }
        if fs::rename(&scratch, &archived).is_err() && !archived.is_dir() {
            refuse!("could not archive build {name} in {}", builds.display());
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&scratch);
    result
}

/// `rustc -vV` of the given compiler.
pub fn toolchain(rustc: &OsStr) -> Result<String, Error> {
    let out = Command::new(rustc)
        .arg("-vV")
        .output()
        .map_err(|e| Error(format!("{}: {e}", rustc.to_string_lossy())))?;
    if !out.status.success() {
        refuse!("{} -vV failed", rustc.to_string_lossy());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archived {
    pub sources: Vec<(String, String)>,
    pub vana_features: Vec<String>,
}

pub fn builds_dir(root: &Path) -> PathBuf {
    main_checkout(root).join(".local/builds")
}

/// The archived listing of build `name`, or None when this machine has none.
pub fn archived(builds: &Path, name: &str) -> Option<Archived> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let text = fs::read_to_string(builds.join(name).join("listing")).ok()?;
    let mut sources = Vec::new();
    let mut vana_features = Vec::new();
    for line in text.lines() {
        match line.split_once(' ') {
            Some(("source", value)) => {
                let (path, object) = value.split_once(' ')?;
                sources.push((path.to_owned(), object.to_owned()));
            }
            Some(("vana-features", value)) => {
                vana_features = value
                    .split(',')
                    .filter(|f| !f.is_empty())
                    .map(str::to_owned)
                    .collect();
                vana_features.sort();
            }
            _ => {}
        }
    }
    sources.sort();
    (!sources.is_empty()).then_some(Archived {
        sources,
        vana_features,
    })
}

/// How builds `a` and `b` relate: `same`, `same-sources`, `other`, or why
/// they cannot be compared here.
pub fn relate(builds: &Path, a: &str, b: &str) -> String {
    if a == b {
        return "same".into();
    }
    match (archived(builds, a), archived(builds, b)) {
        (Some(a), Some(b)) if a == b => "same-sources".into(),
        (Some(_), Some(_)) => "other".into(),
        (None, _) => format!(
            "unknown build {} has no archived sources on this machine",
            &a[..a.len().min(12)]
        ),
        (_, None) => format!(
            "unknown build {} has no archived sources on this machine",
            &b[..b.len().min(12)]
        ),
    }
}

/// Whether archived build `name` was built from `revision`'s sources.
pub fn built_from(root: &Path, name: &str, revision: &str) -> Result<bool, Error> {
    let Some(found) = archived(&builds_dir(root), name) else {
        return Ok(false);
    };
    let listed = fs::read_to_string(root.join(BUILD_SOURCES))?;
    let paths: Vec<&str> = listed.split_whitespace().collect();
    let mut wanted = sources(root, revision, &paths)?;
    wanted.sort();
    Ok(found.sources == wanted)
}
