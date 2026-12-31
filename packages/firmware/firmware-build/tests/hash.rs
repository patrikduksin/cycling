use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use firmware_build::{Build, Scope, name_build};
use sha2::{Digest, Sha256};

const RUSTC: &str = "rustc 1.100.0\n";

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn commit(repo: &Path, message: &str) {
    git(repo, &["add", "-A"]);
    git(
        repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
}

fn scratch() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "hash-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn repo() -> PathBuf {
    let root = scratch().join("repo");
    fs::create_dir_all(root.join("apps")).unwrap();
    fs::create_dir_all(root.join("packages/dev/simulator")).unwrap();
    fs::write(
        root.join("packages/dev/simulator/build-sources"),
        "apps\nCargo.lock\n",
    )
    .unwrap();
    fs::write(root.join("apps/app.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("Cargo.lock"), "version = 4\n").unwrap();
    fs::write(root.join("notes.md"), "notes\n").unwrap();
    fs::write(root.join(".gitignore"), "/.local/\n*.tmp\n").unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    commit(&root, "first");
    root
}

fn build(root: &Path, scope: Scope, features: &str, vana: &str) -> Build {
    name_build(root, scope, features, vana, RUSTC).unwrap()
}

fn firmware(root: &Path) -> Build {
    build(root, Scope::Tree, "", "")
}

#[test]
fn the_name_is_twenty_bytes_of_its_archived_listing() {
    let repo = repo();
    let built = build(&repo, Scope::Tree, "testing", "invariants");
    let archived = repo.join(".local/builds").join(&built.name);
    let listing = fs::read_to_string(archived.join("listing")).unwrap();
    let digest: String = Sha256::digest(listing.as_bytes())[..20]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(built.name, digest);
    assert_eq!(
        listing.lines().collect::<Vec<_>>(),
        [
            format!("tree {}", git(&repo, &["rev-parse", "HEAD^{tree}"])),
            format!("source apps {}", git(&repo, &["rev-parse", "HEAD:apps"])),
            format!(
                "source Cargo.lock {}",
                git(&repo, &["rev-parse", "HEAD:Cargo.lock"])
            ),
            "features testing".into(),
            "vana-features invariants".into(),
            "toolchain rustc 1.100.0".into(),
        ]
    );
    assert_eq!(
        fs::read_to_string(archived.join("commit")).unwrap().trim(),
        git(&repo, &["rev-parse", "HEAD"])
    );
    assert!(!built.dirty);
    assert!(!archived.join("diff.patch").exists());
}

#[test]
fn identical_trees_name_the_same_build_and_an_ignored_file_changes_nothing() {
    let repo = repo();
    let first = firmware(&repo);
    let other = repo.parent().unwrap().join("other");
    git(
        &repo,
        &["worktree", "add", "-q", "--detach", other.to_str().unwrap()],
    );
    assert_eq!(firmware(&other), first);
    fs::write(repo.join("apps/scratch.tmp"), "ignored").unwrap();
    assert_eq!(firmware(&repo), first);
}

#[test]
fn each_input_moves_the_firmware_name() {
    type Change = fn(&Path);
    let changes: [(&str, Change); 4] = [
        ("untracked file", |repo| {
            fs::write(repo.join("apps/new.rs"), "untracked\n").unwrap()
        }),
        ("tracked edit", |repo| {
            fs::write(repo.join("apps/app.rs"), "fn main() { edited }\n").unwrap()
        }),
        ("Cargo.lock", |repo| {
            fs::write(repo.join("Cargo.lock"), "version = 5\n").unwrap()
        }),
        ("outside the sources", |repo| {
            fs::write(repo.join("notes.md"), "edited\n").unwrap()
        }),
    ];
    for (input, change) in changes {
        let repo = repo();
        let before = firmware(&repo);
        change(&repo);
        assert_ne!(firmware(&repo).name, before.name, "{input}");
    }
    let repo = repo();
    let other_rustc = name_build(&repo, Scope::Tree, "", "", "rustc 1.101.0\n").unwrap();
    assert_ne!(other_rustc.name, firmware(&repo).name, "toolchain");
}

#[test]
fn the_simulator_name_moves_with_its_sources_only() {
    let repo = repo();
    let before = build(&repo, Scope::Sources, "", "");
    fs::write(repo.join("notes.md"), "edited\n").unwrap();
    let outside = build(&repo, Scope::Sources, "", "");
    assert_eq!(outside.name, before.name);
    assert!(!outside.dirty);
    fs::write(repo.join("apps/added.rs"), "new\n").unwrap();
    let added = build(&repo, Scope::Sources, "", "");
    assert_ne!(added.name, before.name);
    assert!(added.dirty);
    fs::remove_file(repo.join("Cargo.lock")).unwrap();
    assert_ne!(build(&repo, Scope::Sources, "", "").name, added.name);
}

#[test]
fn the_simulator_name_never_reads_outside_its_sources() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo();
    let before = build(&repo, Scope::Sources, "", "");
    let unreadable = repo.join("scratch/locked.bin");
    fs::create_dir_all(unreadable.parent().unwrap()).unwrap();
    fs::write(&unreadable, "x").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let name = build(&repo, Scope::Sources, "", "").name;
    let status = git(&repo, &["status", "--porcelain"]);
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(name, before.name);
    assert_eq!(status, "?? scratch/");
}

#[test]
fn features_move_the_name_however_cargo_spells_them() {
    let repo = repo();
    let none = firmware(&repo).name;
    let gnss = build(&repo, Scope::Tree, "scripted-gnss,bulk", "").name;
    assert_ne!(gnss, none);
    assert_eq!(
        build(&repo, Scope::Tree, "BULK,scripted_gnss", "").name,
        gnss
    );
    let planted = build(&repo, Scope::Tree, "", "planted_bug").name;
    assert!(planted != none && planted != gnss);
}

#[test]
fn a_dirty_build_archives_the_patch_that_rebuilds_its_tree() {
    let repo = repo();
    fs::write(repo.join("apps/app.rs"), "fn main() { edited }\n").unwrap();
    fs::write(repo.join("apps/new.rs"), "untracked\n").unwrap();
    let built = firmware(&repo);
    assert!(built.dirty);
    let archived = repo.join(".local/builds").join(&built.name);
    let rebuilt = repo.parent().unwrap().join("rebuilt");
    let commit = fs::read_to_string(archived.join("commit")).unwrap();
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            rebuilt.to_str().unwrap(),
            commit.trim(),
        ],
    );
    git(
        &rebuilt,
        &[
            "apply",
            "--binary",
            archived.join("diff.patch").to_str().unwrap(),
        ],
    );
    assert_eq!(
        fs::read_to_string(rebuilt.join("apps/new.rs")).unwrap(),
        "untracked\n"
    );
    assert_eq!(firmware(&rebuilt), built);
}

#[test]
fn dirty_is_this_tree_against_head_whatever_the_archive_holds() {
    let repo = repo();
    let first = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("apps/app.rs"), "fn main() { edited }\n").unwrap();
    let built = firmware(&repo);
    assert!(built.dirty);
    commit(&repo, "edited");
    assert_eq!(
        firmware(&repo),
        Build {
            name: built.name.clone(),
            dirty: false
        },
        "committed since"
    );
    git(&repo, &["reset", "-q", "--soft", &first]);
    assert_eq!(
        firmware(&repo),
        Build {
            name: built.name,
            dirty: true
        },
        "the clean build's archive has no patch"
    );
}

#[test]
fn archiving_keeps_every_build() {
    let repo = repo();
    let first = build(&repo, Scope::Tree, "a", "").name;
    let second = build(&repo, Scope::Tree, "b", "").name;
    let mut archived: Vec<String> = fs::read_dir(repo.join(".local/builds"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    archived.sort();
    let mut expected = vec![first, second];
    expected.sort();
    assert_eq!(archived, expected);
}
