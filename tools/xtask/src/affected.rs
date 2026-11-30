//! The tests a change can affect: the workspace packages that own or read a
//! changed file, and every package that depends on one of them, through
//! nextest's `rdeps()`, which follows dev-dependency edges too.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// The branch a change is measured against.
const BASE: &str = "origin/main";

/// A change under one of these can reach any build or test: workspace,
/// toolchain and nextest configuration, the dev shell, vendored and patched
/// crates, and this selection. So does a workspace package's `Cargo.toml`:
/// features unify across the workspace build.
const EVERYTHING: &[&str] = &[
    ".gitignore",
    "Cargo.lock",
    ".cargo/",
    ".config/",
    "nix/",
    "flake.nix",
    "flake.lock",
    "tools/xtask/",
    "vendor/",
    "patches/",
];

/// Paths a package reads outside its own directory and its dependencies'
/// (`include_bytes!`, fixtures opened by path, build-script inputs). A change
/// to one selects that package. `every_read_across_packages_is_known` fails
/// when a source reads a path this list misses.
const READS: &[(&str, &str)] = &[
    (".agents/skills/ride-trace/SKILL.md", "shell-simulator"),
    ("devices/", "firmware-build"),
    ("devices/c606/", "device"),
    (
        "docs/design/course-navigation/map-approach.svg",
        "shell-simulator",
    ),
    ("tools/devtools/", "shell-simulator"),
    ("tools/simulator/build-sources", "firmware-build"),
    ("tools/simulator/models/", "firmware-build"),
    ("tools/simulator/tests/traces/", "firmware-services"),
];

/// Tracked paths outside every package that no Rust test reads beyond
/// [`READS`] and the [`ALWAYS`] packages. A path in no list runs everything.
const QUIET: &[&str] = &[
    ".agents/",
    ".claude/",
    ".github/",
    ".oxfmtrc.json",
    ".oxlintrc.effect.json",
    ".oxlintrc.json",
    "AGENTS.md",
    "CLAUDE.md",
    "CONTRIBUTING.md",
    "LICENSE",
    "README.md",
    "alchemy.run.ts",
    "apps/companion/",
    "bun.lock",
    "docs/",
    "package.json",
    "skills-lock.json",
    "tools/devtools/",
    "tools/githooks/",
    "tools/terrain/",
    "tsconfig.base.json",
    "web/",
];

/// Selected on every run: xtask's boundary tests read every tracked path and
/// every document.
const ALWAYS: &str = "xtask";

/// A workspace package and its directory relative to the checkout, with a
/// trailing `/`.
pub struct Package {
    pub name: String,
    pub dir: String,
}

#[derive(Debug, PartialEq)]
pub enum Tests {
    All {
        why: String,
    },
    Affected {
        /// The packages whose tests run, with their dependents.
        packages: BTreeSet<String>,
        /// Each changed path with the packages it selected.
        changes: Vec<(String, Vec<String>)>,
    },
}

impl Tests {
    /// The nextest filterset, or `None` for every test.
    pub fn filter(&self) -> Option<String> {
        let Self::Affected { packages, .. } = self else {
            return None;
        };
        let sets: Vec<String> = packages.iter().map(|p| format!("rdeps(={p})")).collect();
        Some(sets.join(" | "))
    }

    pub fn summary(&self) -> String {
        match self {
            Self::All { why } => format!("every test: {why}"),
            Self::Affected { packages, changes } => {
                let selected: Vec<&str> = packages
                    .iter()
                    .map(String::as_str)
                    .filter(|p| *p != ALWAYS)
                    .collect();
                let mut shown: Vec<String> = changes
                    .iter()
                    .take(4)
                    .map(|(path, by)| match by.as_slice() {
                        [] => path.clone(),
                        by => format!("{path} ({})", by.join(", ")),
                    })
                    .collect();
                if changes.len() > shown.len() {
                    shown.push(format!("{} more", changes.len() - shown.len()));
                }
                let what = if selected.is_empty() {
                    String::new()
                } else {
                    format!("{} and their dependents, ", selected.join(", "))
                };
                format!(
                    "the tests of {what}{ALWAYS} always; changed against {BASE}: {}; --all runs every test",
                    shown.join(", ")
                )
            }
        }
    }
}

/// The tests the checkout's changes against the merge-base with
/// [`BASE`] can affect, uncommitted and untracked files included.
pub fn select(root: &Path) -> Tests {
    let all = |why: &str| Tests::All { why: why.into() };
    let Some(base) = git(root, &["merge-base", "HEAD", BASE]) else {
        return all(&format!("no merge-base with {BASE}"));
    };
    let base = base.trim();
    let (Some(diff), Some(untracked)) = (
        git(root, &["diff", "--name-only", "--no-renames", "-z", base]),
        git(root, &["ls-files", "--others", "--exclude-standard", "-z"]),
    ) else {
        return all("git could not list the changes");
    };
    let changed: BTreeSet<&str> = diff
        .split('\0')
        .chain(untracked.split('\0'))
        .filter(|path| !path.is_empty())
        .collect();
    if changed.is_empty() {
        return all(&format!("nothing changed against {BASE}"));
    }
    match packages(root) {
        Ok(packages) => classify(changed, &packages),
        Err(why) => Tests::All { why },
    }
}

/// Every workspace package, from `cargo metadata`.
pub fn packages(root: &Path) -> Result<Vec<Package>, String> {
    let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--no-deps", "--locked"])
        .output()
        .map_err(|e| format!("cargo metadata did not start: {e}"))?;
    if !out.status.success() {
        return Err("cargo metadata failed".into());
    }
    let metadata: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("cargo metadata printed no JSON: {e}"))?;
    let root = root
        .canonicalize()
        .map_err(|e| format!("{}: {e}", root.display()))?;
    let packages = metadata["packages"].as_array().ok_or("no packages")?;
    packages
        .iter()
        .map(|package| {
            let name = package["name"].as_str().ok_or("a package has no name")?;
            let manifest = Path::new(package["manifest_path"].as_str().ok_or("no manifest")?);
            let dir = manifest
                .parent()
                .and_then(|dir| dir.strip_prefix(&root).ok())
                .ok_or_else(|| format!("{name} is outside the checkout"))?;
            Ok(Package {
                name: name.into(),
                dir: format!("{}/", dir.display()),
            })
        })
        .collect()
}

pub fn classify<'a>(changed: impl IntoIterator<Item = &'a str>, packages: &[Package]) -> Tests {
    let mut selected = BTreeSet::from([ALWAYS.to_owned()]);
    let mut changes = Vec::new();
    for path in changed {
        let by = match reach(path, packages) {
            Reach::Everything => {
                return Tests::All {
                    why: format!("{path} changed"),
                };
            }
            Reach::Unknown => {
                return Tests::All {
                    why: format!(
                        "{path} is in no package and on no list in tools/xtask/src/affected.rs"
                    ),
                };
            }
            Reach::Packages(by) => by,
        };
        selected.extend(by.iter().cloned());
        changes.push((path.to_owned(), by));
    }
    Tests::Affected {
        packages: selected,
        changes,
    }
}

enum Reach {
    Everything,
    /// The packages that own or read the path; none for a [`QUIET`] one.
    Packages(Vec<String>),
    Unknown,
}

fn reach(path: &str, packages: &[Package]) -> Reach {
    let owner = packages
        .iter()
        .filter(|package| path.starts_with(&package.dir))
        .max_by_key(|package| package.dir.len());
    let manifest = owner.is_some_and(|owner| path == format!("{}Cargo.toml", owner.dir));
    if manifest || path == "Cargo.toml" || EVERYTHING.iter().any(|prefix| under(path, prefix)) {
        return Reach::Everything;
    }
    let by: Vec<String> = owner
        .map(|owner| owner.name.clone())
        .into_iter()
        .chain(
            READS
                .iter()
                .filter(|(prefix, _)| under(path, prefix))
                .map(|(_, reader)| (*reader).to_owned()),
        )
        .collect();
    if by.is_empty() && !QUIET.iter().any(|prefix| under(path, prefix)) {
        Reach::Unknown
    } else {
        Reach::Packages(by)
    }
}

/// `prefix` names a directory when it ends in `/`, otherwise one file.
fn under(path: &str, prefix: &str) -> bool {
    if prefix.ends_with('/') {
        path.starts_with(prefix)
    } else {
        path == prefix
    }
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests;
