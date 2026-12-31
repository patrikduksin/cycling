use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::{Value, json};

use crate::upgrade::trace_sh;
use crate::{Args, Result, twin};

const REPLAY: &[&str] = &["--mode", "changed", "--model", "--to", "99999:00"];

fn replayed(mut command: Command, trace: &Path, rest: &[String], out: &Path, what: &str) -> Value {
    command.arg("replay").arg(trace).args(REPLAY).args(rest);
    command.arg("--out").arg(out);
    twin::json_of(command, what)
}

fn text(result: &Value) -> String {
    let mut lines = Vec::new();
    for name in ["this", "against"] {
        let replay = &result[name];
        let said = replay["error"]
            .as_str()
            .or(replay["divergence"]["verdict"].as_str())
            .unwrap_or("no verdict");
        lines.push(format!("{name}: {said}"));
    }
    let diff = &result["diff"];
    if diff.is_null() {
        lines.push("diff: a replay wrote no trace".into());
    } else {
        for part in ["seen", "panel", "world"] {
            let found = &diff[part];
            lines.push(match found.is_null() {
                true => format!("{part}: the same"),
                false => format!(
                    "{part}: {} | {} at {} ms",
                    found["a"].as_str().unwrap_or_default(),
                    found["b"].as_str().unwrap_or_default(),
                    found["at_ms"]
                ),
            });
        }
        for exclusion in diff["exclusions"].as_array().into_iter().flatten() {
            lines.push(format!(
                "left out: {}",
                exclusion.as_str().unwrap_or_default()
            ));
        }
    }
    lines.push(format!(
        "artifacts in {}",
        result["out"].as_str().unwrap_or_default()
    ));
    lines.join("\n")
}

pub fn run(root: &Path, mut args: Args) -> Result<ExitCode> {
    let rev = args
        .take_value("against")?
        .ok_or("--against needs a revision")?;
    let as_json = args.take_flag("json");
    let out = args.take_value("out")?.map(PathBuf::from);
    let words = args.words;
    let (trace, rest) = words
        .split_first()
        .ok_or("usage: cargo dev replay <trace> --against REV [replay options]")?;
    let trace = std::path::absolute(trace).map_err(|e| format!("{trace}: {e}"))?;
    let stem = trace.file_stem().unwrap_or_default().to_string_lossy();
    let out = out.unwrap_or_else(|| root.join(format!(".local/replay/{stem}-against")));
    let out = std::path::absolute(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let other = match twin::for_commit(root, &rev, None, Some("changed")) {
        Ok(other) => other,
        Err(error) if as_json => {
            println!("{}", json!({ "error": error }));
            return Ok(ExitCode::from(2));
        }
        Err(error) => return Err(error),
    };
    let mut this = trace_sh(root);
    this.arg("trace");
    let this = replayed(
        this,
        &trace,
        rest,
        &out.join("this"),
        "this checkout's replay",
    );
    let against = replayed(
        Command::new(&other),
        &trace,
        rest,
        &out.join("against"),
        &format!("{rev}'s replay"),
    );
    let traces = [
        out.join("this/replayed.trace"),
        out.join("against/replayed.trace"),
    ];
    let diff = match traces.iter().all(|path| path.exists()) {
        true => {
            let mut diff = trace_sh(root);
            diff.args(["trace", "diff"]).args(&traces);
            twin::json_of(diff, "trace diff")
        }
        false => Value::Null,
    };
    let held = !diff.is_null() && this.get("error").is_none() && against.get("error").is_none();
    let result = json!({"rev": rev, "out": out, "this": this, "against": against, "diff": diff});
    match as_json {
        true => println!("{result}"),
        false => println!("{}", text(&result)),
    }
    Ok(if held {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_names_each_verdict_and_where_the_replays_part() {
        let printed = text(&json!({
            "this": {"divergence": {"verdict": "changed: the rider saw a new toast"}},
            "against": {"error": "no TERRAIN pack"},
            "diff": {
                "seen": {"a": "toast SAVED", "b": "toast none", "at_ms": 4200},
                "panel": null,
                "world": null,
                "exclusions": ["2 phone page frames"],
            },
            "out": "/r/ride-against",
        }));
        assert_eq!(
            printed,
            "this: changed: the rider saw a new toast\nagainst: no TERRAIN pack\n\
             seen: toast SAVED | toast none at 4200 ms\npanel: the same\nworld: the same\n\
             left out: 2 phone page frames\nartifacts in /r/ride-against"
        );
        let unwritten = text(&json!({"this": {}, "against": {}, "diff": null, "out": "/r"}));
        assert!(
            unwritten.contains("diff: a replay wrote no trace"),
            "{unwritten}"
        );
    }
}
