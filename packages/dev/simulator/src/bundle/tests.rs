use super::*;

struct Repo {
    dir: PathBuf,
    build: String,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn commit(dir: &Path, message: &str) -> String {
    git(dir, &["add", "-A"], None).unwrap();
    git(
        dir,
        &[COMMITTER, &["commit", "-q", "-m", message]].concat(),
        None,
    )
    .unwrap();
    git(dir, &["rev-parse", "HEAD"], None).unwrap()
}

fn repo(claimed: Option<&str>) -> Repo {
    let dir = std::env::temp_dir().join(format!("bundle-test-{}-{}", std::process::id(), nanos()));
    std::fs::create_dir_all(dir.join("apps")).unwrap();
    std::fs::create_dir_all(dir.join("packages/dev/simulator")).unwrap();
    std::fs::write(dir.join("apps/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("packages/dev/simulator/build-sources"), "apps\n").unwrap();
    std::fs::write(dir.join(".gitignore"), ".local/\n").unwrap();
    std::os::unix::fs::symlink("apps/main.rs", dir.join("main.rs")).unwrap();
    git(&dir, &["init", "-q", "-b", "main"], None).unwrap();
    let first = commit(&dir, "first");
    std::fs::write(dir.join("apps/main.rs"), "fn main() { patched() }\n").unwrap();
    let second = commit(&dir, "patched");
    let patch = Command::new("git")
        .current_dir(&dir)
        .args(["diff", "--binary", &first, &second])
        .output()
        .unwrap()
        .stdout;
    let apps = git(&dir, &["rev-parse", "HEAD:apps"], None).unwrap();
    let listing = format!(
        "source apps {}\nfeatures \nvana-features \n",
        claimed.unwrap_or(&apps)
    );
    let build = firmware_build::listing_name(&listing);
    let archived = dir.join(".local/builds").join(&build);
    std::fs::create_dir_all(&archived).unwrap();
    std::fs::write(archived.join("listing"), listing).unwrap();
    std::fs::write(archived.join("commit"), format!("{first}\n")).unwrap();
    std::fs::write(archived.join("diff.patch"), patch).unwrap();
    Repo { dir, build }
}

fn diverged() -> Expect {
    Expect::Diverged {
        kind: "Seen".into(),
        at_ms: 2_000,
        detail: "page ride/main, recorded ride/climb".into(),
    }
}

fn write(repo: &Repo, run: Run, course: Option<&Path>, pack: Option<&Path>) -> Result<PathBuf> {
    let trace = repo.dir.join(".local/ride.trace");
    std::fs::write(&trace, b"recorded").unwrap();
    Bundle {
        out: &repo.dir.join(".local/out/failure.bundle"),
        trace: &trace,
        build: &repo.build,
        run,
        expect: diverged(),
        course,
        pack,
    }
    .write_from(&repo.dir)
}

fn extract_in(repo: &Repo, bundle: &Path) -> Result<(Manifest, PathBuf, PathBuf)> {
    let run_dir = repo.dir.join(".local/run");
    let scratch = run_dir.join("tree");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::create_dir_all(run_dir.join("packs")).unwrap();
    let (manifest, entry, _lock) = extract(bundle, &bundles_dir(&repo.dir), &run_dir, &scratch)?;
    Ok((manifest, entry, run_dir))
}

#[test]
fn a_bundle_holds_its_trace_pack_and_the_patched_tree_of_its_build() {
    let repo = repo(None);
    let pack = repo.dir.join(".local/chile.terrain");
    std::fs::write(&pack, b"terrain").unwrap();
    let bundle = write(&repo, Run::Replay { to_ms: 123_456 }, None, Some(&pack)).unwrap();
    let (manifest, entry, run_dir) = extract_in(&repo, &bundle).unwrap();
    assert_eq!(manifest.build, repo.build);
    assert_eq!(manifest.run, Run::Replay { to_ms: 123_456 });
    assert_eq!(manifest.expect, diverged());
    let tree = entry.join("tree");
    assert_eq!(
        std::fs::read_to_string(tree.join("apps/main.rs")).unwrap(),
        "fn main() { patched() }\n",
        "the archived patch is part of the build"
    );
    assert_eq!(
        std::fs::read_link(tree.join("main.rs")).unwrap(),
        Path::new("apps/main.rs")
    );
    assert_eq!(std::fs::read(run_dir.join(TRACE)).unwrap(), b"recorded");
    let (sha256, _) = file_sha256(&pack).unwrap();
    assert_eq!(
        std::fs::read(run_dir.join("packs").join(sha256)).unwrap(),
        b"terrain"
    );
}

#[test]
fn a_tree_that_is_not_its_builds_sources_is_refused() {
    let repo = repo(Some("0123456789abcdef0123456789abcdef01234567"));
    let bundle = write(&repo, Run::Replay { to_ms: 1 }, None, None).unwrap();
    let refused = extract_in(&repo, &bundle).map(|_| ()).unwrap_err();
    assert!(
        refused.starts_with("the bundle's tree is not the sources of build"),
        "{refused}"
    );
}

#[test]
fn a_build_this_machine_did_not_archive_is_not_bundled() {
    let mut repo = repo(None);
    repo.build = "1d38".repeat(10);
    let refused = write(&repo, Run::Replay { to_ms: 1 }, None, None).unwrap_err();
    assert_eq!(
        refused,
        format!(
            "build {} is not archived here; bundle it on the machine that built it",
            repo.build
        )
    );
}

#[test]
fn a_fuzz_run_bundles_a_course_exactly_when_it_rode_one() {
    let repo = repo(None);
    let run = |course| Run::Fuzz {
        seed: 0xff,
        course,
        debug_assertions: true,
    };
    let refused = write(&repo, run(true), None, None).unwrap_err();
    assert_eq!(
        refused,
        "a fuzz run rode a course exactly when the bundle holds one"
    );
    let course = repo.dir.join(".local/course.trace");
    std::fs::write(&course, b"course").unwrap();
    let bundle = write(&repo, run(true), Some(&course), None).unwrap();
    let (manifest, _, run_dir) = extract_in(&repo, &bundle).unwrap();
    assert_eq!(manifest.run, run(true));
    assert_eq!(std::fs::read(run_dir.join(COURSE)).unwrap(), b"course");
}

#[test]
fn a_manifest_is_refused_unless_its_listing_names_its_build() {
    let listing = "source apps 1\n";
    let manifest = |format: u32, build: &str| {
        serde_json::to_vec(&serde_json::json!({
            "format": format,
            "build": build,
            "listing": listing,
            "pack": null,
            "run": {"kind": "fuzz", "seed": "0x00000000000000ff", "course": false, "debug_assertions": false},
            "expect": "faithful",
        }))
        .unwrap()
    };
    let named = firmware_build::listing_name(listing);
    let parsed = parse_manifest(&manifest(FORMAT, &named)).unwrap();
    assert_eq!(
        parsed.run,
        Run::Fuzz {
            seed: 0xff,
            course: false,
            debug_assertions: false
        }
    );
    assert_eq!(parsed.expect, Expect::Faithful);
    assert_eq!(
        parse_manifest(&manifest(1, &named)).unwrap_err(),
        "this bundle is format 1; this checkout runs format 2"
    );
    let other = "0".repeat(40);
    assert_eq!(
        parse_manifest(&manifest(FORMAT, &other)).unwrap_err(),
        "bundle.json's listing is not build 000000000000's"
    );
    assert!(
        parse_manifest(&manifest(FORMAT, "HEAD"))
            .unwrap_err()
            .contains("not 40 hex digits")
    );
}

#[test]
fn nothing_in_a_bundle_leaves_its_tree() {
    assert!(within_tree(Path::new("a/../../etc/passwd")).is_err());
    assert!(within_tree(Path::new("/etc/passwd")).is_err());
    assert_eq!(within_tree(Path::new("./a/b")).unwrap(), Path::new("a/b"));
    assert!(link_stays_inside(
        Path::new("main.rs"),
        Path::new("apps/main.rs")
    ));
    assert!(link_stays_inside(Path::new("a/b/c"), Path::new("../../d")));
    assert!(!link_stays_inside(Path::new("a/b"), Path::new("../../d")));
    assert!(!link_stays_inside(Path::new("a"), Path::new("/etc")));
}

#[test]
fn a_fuzz_finding_reads_back_as_the_bundle_expects_it() {
    let printed = "seeds 1\nFAIL seed=0x00000000000000ff check=\"no panic\" at=step 12 t=0:00:12\n  \
                   index out of bounds at packages/firmware/vana/src/ride/log.rs:88\n  world log 0011\n";
    assert_eq!(
        finding(printed),
        Some(Expect::Found {
            check: "no panic".into(),
            at: "step 12".into(),
            detail: "index out of bounds at packages/firmware/vana/src/ride/log.rs:88".into(),
        })
    );
    assert_eq!(finding("passed 1 seeds\n"), None);
}

#[test]
fn a_run_that_outlives_its_deadline_is_killed_and_named() {
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 5"]);
    let started = Instant::now();
    let refused = finished(command, Duration::from_millis(100), "the nap").unwrap_err();
    assert_eq!(refused, "the nap did not finish within 0.1 s");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn an_entry_through_a_symlink_the_bundle_made_is_refused_before_it_is_written() {
    let repo = repo(None);
    let listing = "source apps 1\n";
    let manifest = serde_json::to_vec(&serde_json::json!({
        "format": FORMAT,
        "build": firmware_build::listing_name(listing),
        "listing": listing,
        "pack": null,
        "run": {"kind": "replay", "to_ms": 1},
        "expect": "faithful",
    }))
    .unwrap();
    let bundle = repo.dir.join(".local/escape.bundle");
    let file = std::fs::File::create(&bundle).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        file,
        flate2::Compression::fast(),
    ));
    append(&mut tar, MANIFEST, &manifest, 0o644).unwrap();
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Symlink);
    link.set_size(0);
    link.set_mode(0o777);
    tar.append_link(&mut link, "tree/a/up", "..").unwrap();
    append(&mut tar, "tree/a/up/up/escaped", b"outside", 0o644).unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    let refused = extract_in(&repo, &bundle).map(|_| ()).unwrap_err();
    assert_eq!(
        refused,
        "tree/a/up/up/escaped goes through the symlink a/up"
    );
    assert!(!repo.dir.join(".local/run/escaped").exists());
}
