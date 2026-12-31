use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{Args, Result, twin};

const FIRST_WORLD_LOG_FORMAT: u8 = 6;
const DUMP_LIMIT: Duration = Duration::from_secs(600);

fn current_format(root: &Path) -> Result<u8> {
    let source = root.join("packages/firmware/services/src/trace.rs");
    let text =
        std::fs::read_to_string(&source).map_err(|e| format!("{}: {e}", source.display()))?;
    text.lines()
        .find_map(|line| {
            line.strip_prefix("pub const VERSION: u8 = ")?
                .strip_suffix(';')?
                .parse()
                .ok()
        })
        .ok_or_else(|| format!("{} declares no trace VERSION", source.display()))
}

pub fn trace_sh(root: &Path) -> Command {
    let mut command = Command::new("bash");
    command
        .current_dir(root)
        .arg(root.join("packages/dev/simulator/trace.sh"));
    command
}

fn upgrade(root: &Path, path: &Path, target: u8, backport: Option<&[u8]>) -> Value {
    let said =
        |format: u8, outcome: String| json!({"trace": path, "format": format, "outcome": outcome});
    let (format, build) = match twin::header(path) {
        Ok(header) => header,
        Err(why) => {
            return json!({"trace": path, "format": null, "outcome": format!("unreadable: {why}")});
        }
    };
    if format == target {
        return said(format, format!("already format {target}"));
    }
    if format < FIRST_WORLD_LOG_FORMAT {
        return said(
            format,
            format!("unreadable, left untouched: format {format} predates the world log"),
        );
    }
    let old = match twin::for_build(root, &build, Some("dump"), backport) {
        Ok(old) => old,
        Err(why) => return said(format, format!("unreadable, left untouched: {why}")),
    };
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let out = path.with_file_name(format!("{stem}.v{target}.trace"));
    let dump = std::env::temp_dir().join(format!(
        "dump-{}-{}.jsonl",
        std::process::id(),
        crate::nanos()
    ));
    let mut command = Command::new(&old);
    command.arg("dump").arg(path);
    let dumped = twin::finished(
        command,
        DUMP_LIMIT,
        &format!("the dump of {}", path.display()),
    );
    let undumped = match dumped {
        Err(why) => return said(format, format!("unreadable, left untouched: {why}")),
        Ok((status, _, err)) if !status.success() => {
            return said(
                format,
                format!(
                    "unreadable, left untouched: {}",
                    String::from_utf8_lossy(&err).trim()
                ),
            );
        }
        Ok((_, text, _)) => {
            if let Err(error) = std::fs::write(&dump, text) {
                return said(format, format!("not upgraded: {}: {error}", dump.display()));
            }
            let mut command = trace_sh(root);
            command
                .args(["trace", "undump"])
                .arg(&dump)
                .arg("--out")
                .arg(&out);
            twin::json_of(command, "trace undump")
        }
    };
    let _ = std::fs::remove_file(&dump);
    if let Some(error) = undumped.get("error") {
        let _ = std::fs::remove_file(&out);
        return said(
            format,
            format!("not upgraded: {}", error.as_str().unwrap_or_default()),
        );
    }
    let stopped = undumped["stopped"].clone();
    let records = undumped["records"].as_u64().unwrap_or(0);
    if records == 0 {
        let _ = std::fs::remove_file(&out);
        let mut result = said(
            format,
            "not upgraded, left untouched: its first record cannot be carried".into(),
        );
        result["stopped"] = stopped;
        return result;
    }
    let outcome = match stopped.is_null() {
        true => format!("upgraded to format {target}"),
        false => format!("upgraded to format {target}, cut short"),
    };
    let mut result = said(format, outcome);
    result["upgraded"] = json!(out);
    result["records"] = json!(records);
    result["stopped"] = stopped;
    result
}

fn described(found: &Value) -> String {
    let mut line = format!(
        "{}: format {}, {}",
        found["trace"].as_str().unwrap_or_default(),
        found["format"],
        found["outcome"].as_str().unwrap_or_default()
    );
    if let Some(upgraded) = found["upgraded"].as_str() {
        line += &format!("\n  {} records in {upgraded}", found["records"]);
    }
    let stopped = &found["stopped"];
    if !stopped.is_null() {
        line += &format!(
            "\n  ends before its pass at {} ms: {}: {}",
            stopped["at_ms"],
            stopped["record"].as_str().unwrap_or_default(),
            stopped["why"].as_str().unwrap_or_default()
        );
    }
    line
}

pub fn run(root: &Path, mut args: Args) -> Result<ExitCode> {
    let as_json = args.take_flag("json");
    let backport = args
        .take_value("patch")?
        .map(|patch| std::fs::read(&patch).map_err(|e| format!("{patch}: {e}")))
        .transpose()?;
    let traces: Vec<PathBuf> = args.rest()?.into_iter().map(PathBuf::from).collect();
    if traces.is_empty() {
        return Err("usage: cargo dev trace upgrade <trace>... [--patch FILE] [--json]".into());
    }
    let target = current_format(root)?;
    let found: Vec<Value> = traces
        .iter()
        .map(|trace| {
            let trace = std::path::absolute(trace).unwrap_or_else(|_| trace.clone());
            upgrade(root, &trace, target, backport.as_deref())
        })
        .collect();
    match as_json {
        true => println!("{}", json!({ "upgraded": found })),
        false => println!(
            "{}",
            found.iter().map(described).collect::<Vec<_>>().join("\n")
        ),
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_checkout_names_its_trace_format() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert!(current_format(&root).unwrap() >= FIRST_WORLD_LOG_FORMAT);
    }

    #[test]
    fn a_trace_in_this_format_or_before_the_world_log_is_left_as_it_is() {
        let dir = std::env::temp_dir().join(format!("upgrade-test-{}", crate::nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let trace = |format: u8| {
            let path = dir.join(format!("v{format}.trace"));
            let mut bytes = vec![0, 0, format];
            bytes.extend([0xab; 20]);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let current = upgrade(root, &trace(9), 9, None);
        assert_eq!(current["outcome"], "already format 9");
        let old = upgrade(root, &trace(5), 9, None);
        assert_eq!(
            old["outcome"],
            "unreadable, left untouched: format 5 predates the world log"
        );
        let unknown = upgrade(root, &trace(8), 9, None);
        assert_eq!(
            unknown["outcome"],
            "unreadable, left untouched: build abababababab is not archived on this machine"
        );
        let stopped = json!({"at_ms": 12, "record": "Gps::fix", "why": "another signature"});
        let text = described(&json!({
            "trace": "/t/ride.trace", "format": 8, "outcome": "upgraded to format 9, cut short",
            "upgraded": "/t/ride.v9.trace", "records": 41, "stopped": stopped,
        }));
        assert_eq!(
            text,
            "/t/ride.trace: format 8, upgraded to format 9, cut short\n  41 records in /t/ride.v9.trace\n  \
             ends before its pass at 12 ms: Gps::fix: another signature"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
