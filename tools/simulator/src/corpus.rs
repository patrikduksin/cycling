use serde::Serialize;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::bundle::{RUN_LIMIT, checkout, finished, nanos};

const JOBS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Passed,
    Stopped,
    Broken,
    #[serde(rename = "not replayed")]
    NotReplayed,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Passed => "passed",
            Self::Stopped => "stopped",
            Self::Broken => "broken",
            Self::NotReplayed => "not replayed",
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Replayed {
    pub trace: PathBuf,
    pub verdict: Verdict,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct Corpus {
    pub corpus: Vec<PathBuf>,
    pub format: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listed: Option<Vec<PathBuf>>,
    pub replayed: Vec<Replayed>,
}

impl Corpus {
    pub fn held(&self) -> bool {
        !self
            .replayed
            .iter()
            .any(|replay| replay.verdict == Verdict::Broken)
    }
}

impl fmt::Display for Corpus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(listed) = self.listed.as_ref().filter(|listed| !listed.is_empty()) {
            return listed
                .iter()
                .try_for_each(|trace| writeln!(f, "{}", trace.display()));
        }
        if self.replayed.is_empty() {
            let places: Vec<String> = self
                .corpus
                .iter()
                .map(|dir| dir.display().to_string())
                .collect();
            return writeln!(
                f,
                "corpus: no format-{} trace in {}; skipped",
                self.format,
                places.join(" or ")
            );
        }
        for replay in &self.replayed {
            writeln!(f, "{:<12} {}", replay.verdict, replay.trace.display())?;
            if !replay.detail.is_empty() {
                writeln!(f, "             {}", replay.detail)?;
            }
        }
        let broken = self
            .replayed
            .iter()
            .filter(|r| r.verdict == Verdict::Broken);
        writeln!(
            f,
            "corpus: {} replayed, {} broken",
            self.replayed.len(),
            broken.count()
        )
    }
}

fn traces(directories: &[PathBuf], format: u8) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack: Vec<PathBuf> = directories.iter().filter(|d| d.is_dir()).cloned().collect();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "trace")
                && !path.ends_with("replayed.trace")
                && header_format(&path) == Some(format)
            {
                let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
                found.push((modified, path));
            }
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, path)| path).collect()
}

fn header_format(path: &Path) -> Option<u8> {
    let mut head = [0u8; 3];
    std::io::Read::read_exact(&mut std::fs::File::open(path).ok()?, &mut head).ok()?;
    Some(head[2])
}

fn judged(trace: PathBuf, replayed: Result<serde_json::Value, String>) -> Replayed {
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
    let (verdict, detail) = match replayed {
        Err(why) => (Verdict::NotReplayed, why),
        Ok(doc) if doc.get("error").is_some() => (Verdict::NotReplayed, text(&doc["error"])),
        Ok(doc) if doc["stopped"].is_null() => {
            (Verdict::Passed, text(&doc["divergence"]["verdict"]))
        }
        Ok(doc) if doc["stopped"]["kind"] == "Panicked" => {
            (Verdict::Broken, text(&doc["stopped"]["detail"]))
        }
        Ok(doc) => (Verdict::Stopped, text(&doc["stopped"]["detail"])),
    };
    Replayed {
        trace,
        verdict,
        detail,
    }
}

fn replay(tool: &Path, trace: &Path, out: &Path) -> Result<serde_json::Value, String> {
    let mut command = Command::new(tool);
    command.arg("replay").arg(trace);
    command.args([
        "--mode", "changed", "--to", "99999:00", "--every", "99999:00",
    ]);
    command.args(["--no-bundle", "--json", "--out"]).arg(out);
    let what = format!("the replay of {}", trace.display());
    let (_, stdout) = finished(command, RUN_LIMIT, &what)?;
    serde_json::from_slice(&stdout).map_err(|_| format!("{what} printed no JSON"))
}

pub fn corpus(tool: &Path, last: Option<usize>, list: bool) -> Result<Corpus, String> {
    let local = firmware_build::main_checkout(&checkout()?).join(".local");
    let directories = vec![local.join("ride-trace"), local.join("traces")];
    let format = firmware_services::trace::VERSION;
    let mut chosen = traces(&directories, format);
    chosen.truncate(last.unwrap_or(usize::MAX));
    if list {
        return Ok(Corpus {
            corpus: directories,
            format,
            listed: Some(chosen),
            replayed: Vec::new(),
        });
    }
    let scratch = std::env::temp_dir().join(format!("corpus-{}-{}", std::process::id(), nanos()));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut replayed: Vec<(usize, Replayed)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..JOBS.min(chosen.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(trace) = chosen.get(at) else {
                            return done;
                        };
                        let out = scratch.join(at.to_string());
                        done.push((at, judged(trace.clone(), replay(tool, trace, &out))));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("a replay worker panicked"))
            .collect()
    });
    let _ = std::fs::remove_dir_all(&scratch);
    replayed.sort_by_key(|(at, _)| *at);
    Ok(Corpus {
        corpus: directories,
        format,
        listed: None,
        replayed: replayed.into_iter().map(|(_, replay)| replay).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_panic_breaks_the_corpus_and_a_stop_is_only_printed() {
        let trace = || PathBuf::from("ride.trace");
        let passed = judged(
            trace(),
            Ok(json!({"stopped": null, "divergence": {"verdict": "the same"}})),
        );
        let stopped = judged(
            trace(),
            Ok(json!({"stopped": {"kind": "Unrecorded", "detail": "Gps::fix"}})),
        );
        let broken = judged(
            trace(),
            Ok(json!({"stopped": {"kind": "Panicked", "detail": "overflow"}})),
        );
        let failed = judged(trace(), Ok(json!({"error": "no TERRAIN pack"})));
        let timed_out = judged(
            trace(),
            Err("the replay did not finish within 600 s".into()),
        );
        assert_eq!(
            [&passed, &stopped, &broken, &failed, &timed_out]
                .map(|r| (r.verdict, r.detail.as_str())),
            [
                (Verdict::Passed, "the same"),
                (Verdict::Stopped, "Gps::fix"),
                (Verdict::Broken, "overflow"),
                (Verdict::NotReplayed, "no TERRAIN pack"),
                (
                    Verdict::NotReplayed,
                    "the replay did not finish within 600 s"
                ),
            ]
        );
        let corpus = |replayed| Corpus {
            corpus: vec![],
            format: 9,
            listed: None,
            replayed,
        };
        assert!(corpus(vec![passed, stopped]).held());
        assert!(!corpus(vec![broken]).held());
    }

    #[test]
    fn the_corpus_is_this_format_newest_first_without_replays_own_traces() {
        let dir = std::env::temp_dir().join(format!("corpus-test-{}", nanos()));
        let nested = dir.join("ride-trace/2026");
        std::fs::create_dir_all(&nested).unwrap();
        let write = |path: PathBuf, format: u8, age_s: u64| {
            std::fs::write(&path, [0, 0, format, 1, 2]).unwrap();
            let when = std::time::SystemTime::now() - std::time::Duration::from_secs(age_s);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
            path
        };
        let old = write(dir.join("ride-trace/old.trace"), 9, 100);
        let new = write(nested.join("new.trace"), 9, 10);
        write(nested.join("replayed.trace"), 9, 1);
        write(dir.join("ride-trace/v8.trace"), 8, 1);
        write(dir.join("ride-trace/notes.txt"), 9, 1);
        let found = traces(&[dir.join("ride-trace"), dir.join("traces")], 9);
        assert_eq!(found, [new, old]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
