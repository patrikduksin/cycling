//! The trace tool, VANA's host twin, of an archived build, and what it says
//! about a trace that build recorded: the moments the rider marked, and
//! whether the trace replays faithfully, where a divergence is a recording bug.
//!
//! A build runs as `packages/dev/simulator/trace.sh` builds the tool, in a scratch
//! detached worktree that is removed afterwards; the binary is cached in the
//! primary checkout's `.local/tools/trace`, which trace.sh shares. A clean
//! commit is cached by its id. A patched build is cached by the binary's own
//! build hash, beside a note of what it was built from, so it is never served
//! as the clean commit.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::layout::hex;

const HEADER_LEN: usize = 23;
/// A cold build of the trace tool takes a few minutes; another build holds the lock that long.
const BUILD_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(900);
/// A twin's query or faithful replay of one ride.
const TWIN_SECONDS: std::time::Duration = std::time::Duration::from_secs(600);
const NO_BUILD: &str = "0000000000000000000000000000000000000000";

pub fn header(path: &Path) -> Result<(u8, String)> {
    let mut head = [0u8; HEADER_LEN];
    std::io::Read::read_exact(
        &mut std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?,
        &mut head,
    )
    .map_err(|_| format!("{}: too short for a trace header", path.display()))?;
    Ok((head[2], hex(&head[3..HEADER_LEN])))
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A detached worktree of `commit` at `place` whose files all carry fresh
/// mtimes: the seed hook would give them the primary checkout's, and cargo
/// would then take units the shared target dir holds from another commit as
/// this build's.
fn add_worktree_with_fresh_mtimes(root: &Path, place: &str, commit: &str) -> Result<String> {
    let add = [
        "-c",
        "core.hooksPath=/dev/null",
        "worktree",
        "add",
        "--detach",
        "--quiet",
    ];
    git(root, &[&add[..], &[place, commit]].concat())
}

fn apply(directory: &Path, patch: &[u8], only: Option<&str>) -> Result<()> {
    let mut command = Command::new("git");
    command
        .current_dir(directory)
        .args(["apply", "--binary", "--allow-empty"])
        .env(
            "GIT_CEILING_DIRECTORIES",
            directory.parent().unwrap_or(directory),
        );
    if let Some(only) = only {
        command.arg(format!("--include={only}"));
    }
    let mut child = command
        .arg("-")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git apply: {e}"))?;
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), patch)
        .map_err(|e| format!("git apply: {e}"))?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git apply: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "the archived patch did not apply: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// The replay modes the trace tool of `commit` with `patch` has, read from its sources.
fn capabilities(root: &Path, commit: &str, patch: Option<&[u8]>) -> Result<Vec<String>> {
    let files = git(root, &["ls-tree", "-r", "--name-only", commit])?;
    let simulator = files
        .lines()
        .find_map(|file| file.strip_suffix("/simulator/Cargo.toml"))
        .ok_or("no simulator in the archived tree")?;
    let modes = format!("{simulator}/simulator/trace-capabilities");
    let scratch = scratch_dir(root, "capabilities")?;
    let listed = scratch.join(&modes);
    let result = (|| {
        std::fs::create_dir_all(listed.parent().unwrap()).map_err(|e| e.to_string())?;
        if let Ok(text) = git(root, &["show", &format!("{commit}:{modes}")]) {
            std::fs::write(&listed, text).map_err(|e| e.to_string())?;
        }
        if let Some(patch) = patch {
            apply(&scratch, patch, Some(&modes))?;
        }
        Ok(std::fs::read_to_string(&listed)
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect())
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn cache(root: &Path) -> PathBuf {
    firmware_build::main_checkout(root).join(".local/tools/trace")
}

fn scratch_dir(root: &Path, prefix: &str) -> Result<PathBuf> {
    let parent = cache(root).parent().unwrap().to_owned();
    let place = parent.join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        crate::nanos()
    ));
    std::fs::create_dir_all(&place).map_err(|e| format!("{}: {e}", place.display()))?;
    Ok(place)
}

fn build_hash_of(binary: &Path) -> Result<String> {
    let out = Command::new(binary)
        .arg("--build-hash")
        .output()
        .map_err(|e| format!("{}: {e}", binary.display()))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Build the trace tool of the checkout at `source` and copy it into the cache as `.trace.<n>`.
fn build(root: &Path, source: &Path) -> Result<PathBuf> {
    let target = firmware_build::main_checkout(root).join("target");
    std::fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
    let lock = std::fs::File::create(target.join(".trace-build.lock"))
        .map_err(|e| format!("{}: {e}", target.display()))?;
    let waited = std::time::Instant::now();
    while lock.try_lock().is_err() {
        if waited.elapsed() > BUILD_LOCK_WAIT {
            return Err(format!(
                "another trace tool build held {} for {} s",
                target.join(".trace-build.lock").display(),
                BUILD_LOCK_WAIT.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    eprintln!(
        "building the trace tool of {} (cached afterwards)",
        source.display()
    );
    let out = crate::cargo(source)
        .env("CARGO_TARGET_DIR", &target)
        .args([
            "build",
            "-q",
            "--profile",
            "tools",
            "-p",
            "shell-simulator",
            "--locked",
        ])
        .args([
            "--no-default-features",
            "--bin",
            "trace",
            "--message-format=json-render-diagnostics",
        ])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "the trace tool of {} did not build",
            source.display()
        ));
    }
    let built = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|message| {
            message["reason"] == "compiler-artifact" && message["target"]["name"] == "trace"
        })
        .and_then(|message| message["executable"].as_str().map(PathBuf::from))
        .ok_or("cargo built no trace binary")?;
    let copy = cache(root).join(format!(".trace.{}", crate::nanos()));
    std::fs::create_dir_all(cache(root)).map_err(|e| e.to_string())?;
    std::fs::copy(&built, &copy).map_err(|e| format!("{}: {e}", copy.display()))?;
    Ok(copy)
}

pub fn for_build(
    root: &Path,
    name: &str,
    needs: Option<&str>,
    backport: Option<&[u8]>,
) -> Result<PathBuf> {
    let archived = firmware_build::builds_dir(root).join(name);
    let commit = std::fs::read_to_string(archived.join("commit")).map_err(|_| {
        format!(
            "build {} is not archived on this machine",
            &name[..name.len().min(12)]
        )
    })?;
    let mut patch = std::fs::read(archived.join("diff.patch")).ok();
    if let Some(backport) = backport {
        patch.get_or_insert_default().extend_from_slice(backport);
    }
    for_commit(root, commit.trim(), patch, needs)
}

pub fn for_commit(
    root: &Path,
    rev: &str,
    patch: Option<Vec<u8>>,
    needs: Option<&str>,
) -> Result<PathBuf> {
    let commit = git(
        root,
        &["rev-parse", "--verify", &format!("{rev}^{{commit}}")],
    )?;
    if let Some(needs) = needs
        && !capabilities(root, &commit, patch.as_deref())?
            .iter()
            .any(|mode| mode == needs)
    {
        return Err(format!(
            "the trace tool of {} has no --mode {needs}",
            &commit[..12]
        ));
    }
    let directory = cache(root);
    let key = patch.as_ref().map(|patch| {
        let mut digest = Sha256::new();
        digest.update(commit.as_bytes());
        digest.update([0]);
        digest.update(patch);
        hex(&digest.finalize())
    });
    match &key {
        None if directory.join(&commit).is_file() => return Ok(directory.join(&commit)),
        Some(key) => {
            let note = format!("{key}\n");
            for entry in std::fs::read_dir(&directory)
                .into_iter()
                .flatten()
                .flatten()
            {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "from")
                    && std::fs::read_to_string(&path).is_ok_and(|text| text == note)
                    && path.with_extension("").is_file()
                {
                    return Ok(path.with_extension(""));
                }
            }
        }
        None => {}
    }
    let place = scratch_dir(root, "twin")?;
    std::fs::remove_dir(&place).map_err(|e| e.to_string())?;
    let place_text = place.display().to_string();
    let built = add_worktree_with_fresh_mtimes(root, &place_text, &commit)
        .and_then(|_| match &patch {
            Some(patch) => apply(&place, patch, None),
            None => Ok(()),
        })
        .and_then(|()| build(root, &place));
    let _ = git(root, &["worktree", "remove", "--force", &place_text]);
    let _ = std::fs::remove_dir_all(&place);
    let _ = git(root, &["worktree", "prune"]);
    let built = built?;
    let name = match &key {
        None => commit.clone(),
        Some(_) => format!("build-{}", build_hash_of(&built)?),
    };
    let kept = directory.join(&name);
    std::fs::rename(&built, &kept).map_err(|e| format!("{}: {e}", kept.display()))?;
    if let Some(key) = key {
        std::fs::write(kept.with_extension("from"), format!("{key}\n"))
            .map_err(|e| e.to_string())?;
    }
    Ok(kept)
}

pub fn finished(
    mut command: Command,
    limit: std::time::Duration,
    what: &str,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{what} did not start: {error}"))?;
    let drain = |mut pipe: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = pipe.read_to_end(&mut text);
            text
        })
    };
    let out = drain(Box::new(child.stdout.take().unwrap()));
    let err = drain(Box::new(child.stderr.take().unwrap()));
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{what} did not finish within {} s",
                    limit.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(error) => return Err(format!("{what}: {error}")),
        }
    };
    Ok((
        status,
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    ))
}

pub fn json_of(mut command: Command, what: &str) -> Value {
    command.arg("--json");
    match finished(command, TWIN_SECONDS, what) {
        Err(error) => json!({ "error": error }),
        Ok((_, out, err)) => serde_json::from_slice(&out).unwrap_or_else(|_| {
            let said = String::from_utf8_lossy(&err).trim().to_owned();
            match said.is_empty() {
                true => json!({ "error": format!("{what} printed no JSON") }),
                false => json!({ "error": said }),
            }
        }),
    }
}

fn run_json(binary: &Path, args: &[&str], env: &[(&str, PathBuf)]) -> Value {
    let mut command = Command::new(binary);
    command
        .args(args)
        .envs(env.iter().map(|(key, value)| (*key, value)));
    json_of(command, &format!("{} {}", binary.display(), args[0]))
}

fn terrain_packs(root: &Path) -> PathBuf {
    std::env::var_os("CYCLING_TERRAIN_PACKS")
        .map(PathBuf::from)
        .unwrap_or_else(|| firmware_build::main_checkout(root).join(".local/terrain"))
}

/// The marks in `trace`, listed by the trace tool of the build that recorded it, or {skipped: why}.
fn marks(root: &Path, trace: &Path, build: &str) -> Value {
    let binary = match for_build(root, build, None, None) {
        Ok(binary) => binary,
        Err(why) => return json!({"skipped": why}),
    };
    let listed = run_json(
        &binary,
        &[
            "find",
            &trace.display().to_string(),
            "mark",
            "--limit",
            "all",
        ],
        &[],
    );
    match listed.get("found") {
        Some(found) => found.clone(),
        None => {
            json!({"skipped": format!("the trace tool of build {} lists no marks: {}", &build[..12], listed["error"])})
        }
    }
}

/// {ok, ended, exclusions} of `trace` replayed faithfully under the twin of
/// `build`, or {skipped: why}. A verdict is cached by the trace's SHA-256 and the build.
fn faithful(root: &Path, trace: &Path, build: &str) -> Result<Value> {
    let digest = hex(&Sha256::digest(
        std::fs::read(trace).map_err(|e| e.to_string())?,
    ));
    let cached = firmware_build::main_checkout(root)
        .join(format!(".local/traces/.faithful/{digest}-{build}.json"));
    if let Some(verdict) = std::fs::read_to_string(&cached)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
    {
        return Ok(verdict);
    }
    let binary = match for_build(root, build, Some("faithful"), None) {
        Ok(binary) => binary,
        Err(why) => return Ok(json!({"skipped": why})),
    };
    let own = build_hash_of(&binary)?;
    let relation = firmware_build::relate(&firmware_build::builds_dir(root), &own, build);
    if !matches!(relation.as_str(), "same" | "same-sources") {
        return Ok(
            json!({"skipped": format!("the twin {} is not the build {} that recorded the trace: {relation}", &own[..own.len().min(12)], &build[..12])}),
        );
    }
    let out = scratch_dir(root, "faithful")?;
    let replayed = run_json(
        &binary,
        &[
            "replay",
            &trace.display().to_string(),
            "--mode",
            "faithful",
            "--to",
            "99999:00",
            "--every",
            "99999:00",
            "--out",
            &out.join("replay").display().to_string(),
        ],
        &[("CYCLING_TERRAIN_PACKS", terrain_packs(root))],
    );
    let _ = std::fs::remove_dir_all(&out);
    let verdict = if let Some(left) = replayed.get("left") {
        json!({"ok": false, "ended": left, "exclusions": []})
    } else if let Some(pack) = replayed.get("no_pack") {
        return Ok(json!({"skipped": format!("no TERRAIN pack {pack}")}));
    } else if let Some(error) = replayed.get("error") {
        return Ok(
            json!({"skipped": format!("the twin of build {} did not replay it: {error}", &build[..12])}),
        );
    } else {
        let ok = replayed["divergence"]["ok"] == true;
        json!({
            "ok": ok,
            "ended": if ok { replayed["faithful"]["ended"].clone() } else { replayed["divergence"]["verdict"].clone() },
            "exclusions": replayed["faithful"]["exclusions"],
        })
    };
    std::fs::create_dir_all(cached.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&cached, verdict.to_string()).map_err(|e| e.to_string())?;
    Ok(verdict)
}

/// Add to a pulled trace its marks and faithful verdict, each from the build that recorded it.
pub fn judge(root: &Path, result: &mut Value) -> Result<()> {
    let started = std::time::Instant::now();
    let path = root.join(result["path"].as_str().ok_or("the pull names no path")?);
    match header(&path) {
        Ok((_, build)) if build != NO_BUILD => {
            result["marks"] = marks(root, &path, &build);
            result["faithful"] = faithful(root, &path, &build)?;
        }
        Ok(_) => {
            result["marks"] = json!({"skipped": "the trace names no build"});
            result["faithful"] = result["marks"].clone();
        }
        Err(why) => {
            result["marks"] = json!({"skipped": why});
            result["faithful"] = result["marks"].clone();
        }
    }
    result["timing"]["judge_s"] =
        json!((started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0);
    Ok(())
}

pub fn marks_text(marks: &Value) -> String {
    match marks {
        Value::Array(marks) if marks.is_empty() => "marks: none".into(),
        Value::Array(marks) => std::iter::once("marks:".to_owned())
            .chain(
                marks
                    .iter()
                    .map(|mark| format!("  mark {}", mark["text"].as_str().unwrap_or(""))),
            )
            .collect::<Vec<_>>()
            .join("\n"),
        other => format!("marks: unread, {}", other["skipped"].as_str().unwrap_or("")),
    }
}
