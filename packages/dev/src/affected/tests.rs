use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use super::{
    ALWAYS, EVERYTHING, Package, QUIET, READS, Reach, Tests, classify, packages, reach, under,
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn tracked(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args(["ls-files", "-z"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Each workspace package with every workspace package it depends on through
/// an edge of any kind, as nextest's `rdeps()` follows them.
fn dependencies(root: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let out = Command::new(env!("CARGO"))
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--locked", "--offline"])
        .output()
        .unwrap();
    assert!(out.status.success(), "cargo metadata failed");
    let metadata: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let members: BTreeSet<&str> = metadata["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    let names: BTreeMap<&str, &str> = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    let direct: BTreeMap<&str, Vec<&str>> = metadata["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| {
            let deps = node["deps"].as_array().unwrap();
            let deps = deps
                .iter()
                .map(|dep| dep["pkg"].as_str().unwrap())
                .collect();
            (node["id"].as_str().unwrap(), deps)
        })
        .collect();
    members
        .iter()
        .map(|member| {
            let mut seen = BTreeSet::new();
            let mut todo = direct[member].clone();
            while let Some(id) = todo.pop() {
                if seen.insert(id) {
                    todo.extend(direct.get(id).into_iter().flatten());
                }
            }
            let deps = seen
                .into_iter()
                .filter(|id| members.contains(id))
                .map(|id| names[id].to_owned())
                .collect();
            (names[member].to_owned(), deps)
        })
        .collect()
}

/// What a literal path is relative to.
#[derive(Clone, Copy)]
enum Base {
    /// `include_bytes!` and `#[path]`.
    File,
    /// The directory cargo and nextest run build scripts and tests in.
    Package,
}

struct Literal {
    value: String,
    base: Base,
}

fn string(token: &TokenTree) -> Option<String> {
    let TokenTree::Literal(literal) = token else {
        return None;
    };
    let text = literal.to_string();
    if !(text.starts_with('"') || text.starts_with("r\"") || text.starts_with("r#")) {
        return None;
    }
    syn::parse_str::<syn::LitStr>(&text)
        .ok()
        .map(|lit| lit.value())
}

fn literals(tokens: TokenStream, out: &mut Vec<Literal>) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (i, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Group(group) => {
                let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                let before = |n: usize| i.checked_sub(n).map(|at| &tokens[at]);
                let include = matches!(
                    (before(2), before(1)),
                    (Some(TokenTree::Ident(name)), Some(TokenTree::Punct(bang)))
                        if bang.as_char() == '!'
                            && ["include_str", "include_bytes", "include"]
                                .contains(&name.to_string().as_str())
                );
                let path = group.delimiter() == Delimiter::Bracket
                    && matches!(before(1), Some(TokenTree::Punct(hash)) if hash.as_char() == '#')
                    && matches!(inner.as_slice(), [TokenTree::Ident(name), TokenTree::Punct(eq), _]
                        if name == "path" && eq.as_char() == '=');
                let named = if include {
                    inner.first()
                } else if path {
                    inner.get(2)
                } else {
                    None
                };
                if let Some(value) = named.and_then(string) {
                    out.push(Literal {
                        value,
                        base: Base::File,
                    });
                }
                literals(group.stream(), out);
            }
            token => {
                if let Some(value) = string(token) {
                    out.push(Literal {
                        value,
                        base: Base::Package,
                    });
                }
            }
        }
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if !folded.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            component => folded.push(component),
        }
    }
    folded.starts_with(root).then_some(folded)
}

/// The part of a literal that can name a path: without a leading
/// placeholder (a directory formatted in front) or `/`, and up to the last
/// `/` before the next placeholder.
fn path_part(value: &str) -> &str {
    let value = match value.strip_prefix('{') {
        Some(rest) => rest.split_once('}').map_or("", |(_, rest)| rest),
        None => value,
    };
    let value = match value.split_once('{') {
        Some((head, _)) => head.rsplit_once('/').map_or("", |(dir, _)| dir),
        None => value,
    };
    value.trim_start_matches('/')
}

/// Every checkout path a package's sources name outside its own directory: a
/// literal that starts with `../`, and, in a file that climbs to the checkout
/// root (by relative path or `git rev-parse --show-toplevel`), every
/// literal naming a path that exists from the root. A bare `..` is test data
/// for path checks, not a read.
fn reads(root: &Path, package: &Package) -> Vec<(String, String)> {
    let dir = root.join(&package.dir);
    let mut files = Vec::new();
    rust_files(&dir, &mut files);
    let mut named = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        let source = file.strip_prefix(root).unwrap().display().to_string();
        let mut found = Vec::new();
        literals(
            text.parse()
                .unwrap_or_else(|e| panic!("{source} does not lex: {e}")),
            &mut found,
        );
        let mut from_root = false;
        for literal in &found {
            let value = path_part(&literal.value);
            from_root |= literal.value == "--show-toplevel";
            if !value.starts_with("../") {
                continue;
            }
            let base = match literal.base {
                Base::File => file.parent().unwrap(),
                Base::Package => &dir,
            };
            match inside(root, &base.join(value)) {
                Some(path) if path == root => from_root = true,
                Some(path) if path.exists() => named.push((path, source.clone())),
                _ => {}
            }
        }
        if !from_root {
            continue;
        }
        for literal in &found {
            let value = path_part(&literal.value).trim_end_matches('/');
            // A bare word such as a profile name ("tools") is not a path.
            if value.is_empty()
                || value == "."
                || value.starts_with("..")
                || value.contains(char::is_whitespace)
                || !value.contains(['/', '.'])
            {
                continue;
            }
            let path = root.join(value);
            if path.exists() {
                named.push((path, source.clone()));
            }
        }
    }
    named
        .into_iter()
        .filter(|(path, _)| !path.starts_with(&dir))
        .map(|(path, source)| {
            let relative = path.strip_prefix(root).unwrap().display().to_string();
            let relative = if path.is_dir() {
                format!("{relative}/")
            } else {
                relative
            };
            (relative, source)
        })
        .collect()
}

#[test]
fn every_read_across_packages_is_known() {
    let root = root();
    let packages = packages(&root).unwrap();
    let dependencies = dependencies(&root);
    let tracked = tracked(&root);
    let mut missed = BTreeSet::new();
    for package in packages.iter().filter(|package| package.name != ALWAYS) {
        let reader = &package.name;
        for (read, source) in reads(&root, package) {
            let files = tracked
                .iter()
                .filter(|file| *file == &read || read.ends_with('/') && file.starts_with(&read));
            for file in files {
                let selected = match classify([file.as_str()], &packages) {
                    Tests::All { .. } => true,
                    Tests::Affected { packages, .. } => packages
                        .iter()
                        .any(|p| p == reader || dependencies[reader].contains(p)),
                };
                if !selected {
                    missed.insert(format!("{source} reads {read}: add (\"{read}\", \"{reader}\") to READS, or a narrower path ({file})"));
                    break;
                }
            }
        }
    }
    assert!(
        missed.is_empty(),
        "a change to these selects no test that reads it:\n{}",
        missed.into_iter().collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn every_tracked_path_has_an_owner_or_a_list() {
    let root = root();
    let packages = packages(&root).unwrap();
    let unknown: Vec<String> = tracked(&root)
        .into_iter()
        .filter(|path| matches!(reach(path, &packages), Reach::Unknown))
        .collect();
    assert!(
        unknown.is_empty(),
        "{unknown:?} are in no package: name them in EVERYTHING, READS or QUIET"
    );
}

#[test]
fn every_list_entry_names_a_tracked_path_and_a_package() {
    let root = root();
    let tracked = tracked(&root);
    let names: BTreeSet<String> = packages(&root)
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    let prefixes = EVERYTHING
        .iter()
        .chain(QUIET)
        .chain(READS.iter().map(|(prefix, _)| prefix));
    for prefix in prefixes {
        assert!(
            tracked.iter().any(|path| under(path, prefix)),
            "{prefix} names no tracked path"
        );
    }
    for (_, reader) in READS {
        assert!(names.contains(*reader), "{reader} is no workspace package");
    }
}

fn selected(changed: &[&str]) -> Tests {
    classify(changed.iter().copied(), &packages(&root()).unwrap())
}

fn affected(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn ci_checks_blood_when_its_sources_or_comparisons_change() {
    for (path, expected) in [
        ("packages/firmware/blood/vana/ride/control.blood", true),
        ("packages/firmware/blood/tools/simulator.test.js", true),
        ("packages/dev/simulator/tests/blood.rs", true),
        ("packages/dev/simulator/tests/blood/settings.rs", true),
        ("packages/dev/src/device/transfer.rs", true),
        ("packages/dev/src/device/volumes.rs", true),
        ("packages/dev/src/device/volumes/blood.rs", true),
        ("packages/firmware/vana/web/src/index.html", true),
        ("nix/blood.nix", true),
        ("docs/dev-setup.md", false),
        ("packages/web/README.md", false),
    ] {
        let jobs = crate::jobs(&selected(&[path]));
        assert_eq!(
            jobs.iter().any(|job| job.name == "blood"),
            expected,
            "{path}"
        );
    }
}

#[test]
fn a_change_selects_its_package_and_the_packages_that_read_it() {
    let Tests::Affected { packages, .. } = selected(&["packages/firmware/vana/src/app.rs"]) else {
        panic!("an app edit selects packages");
    };
    assert_eq!(packages, affected(&["vana", "xtask"]));
    let tests = selected(&[
        "packages/firmware/services/src/lib.rs",
        "packages/dev/simulator/tests/traces/laps-and-a-menu.trace",
    ]);
    assert_eq!(
        tests.filter().as_deref(),
        Some("rdeps(=firmware-services) | rdeps(=shell-simulator) | rdeps(=xtask)")
    );
    let Tests::Affected { packages, .. } =
        selected(&["docs/dev-setup.md", "packages/web/README.md"])
    else {
        panic!("documents select packages");
    };
    assert_eq!(packages, affected(&["xtask"]));
}

#[test]
fn a_shared_or_unknown_path_runs_every_test() {
    for path in [
        "Cargo.lock",
        "Cargo.toml",
        "packages/firmware/vana/Cargo.toml",
        ".config/nextest.toml",
        "packages/dev/src/main.rs",
        "vendor/trouble-host/src/lib.rs",
        "nix/shell.nix",
        "a-new-directory/file.rs",
    ] {
        let tests = selected(&["packages/firmware/vana/src/app.rs", path]);
        assert!(matches!(tests, Tests::All { .. }), "{path} runs every test");
        assert_eq!(tests.filter(), None);
    }
    assert!(matches!(
        selected(&["packages/companion/data/Cargo.toml"]),
        Tests::Affected { .. }
    ));
}
