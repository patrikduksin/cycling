use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{Args, Result, twin};

const TRACES: &str = "traces/";
const UNIT: &str = "cycling-nightly";
const LIST_LIMIT: Duration = Duration::from_secs(120);
const PULL_LIMIT: Duration = Duration::from_secs(1800);
const CORPUS_LIMIT: Duration = Duration::from_secs(3600);
const FORGE_LIMIT: Duration = Duration::from_secs(60);

pub trait Forge {
    fn filed(&self, mark: &str) -> bool;
    fn file(&self, title: &str, body: &str) -> Result<()>;
}

struct Gh(PathBuf);

impl Forge for Gh {
    fn filed(&self, mark: &str) -> bool {
        let mut command = Command::new("gh");
        command
            .current_dir(&self.0)
            .args(["issue", "list", "--state", "all", "--json", "number"]);
        command.args(["--search", &format!("\"{mark}\" in:body")]);
        match twin::finished(command, FORGE_LIMIT, "gh issue list") {
            Ok((status, out, _)) if status.success() => {
                serde_json::from_slice::<Vec<Value>>(&out).is_ok_and(|found| !found.is_empty())
            }
            _ => false,
        }
    }

    fn file(&self, title: &str, body: &str) -> Result<()> {
        let mut command = Command::new("gh");
        command
            .current_dir(&self.0)
            .args(["issue", "create", "--title", title, "--body", body]);
        match twin::finished(command, FORGE_LIMIT, "gh issue create")? {
            (status, _, _) if status.success() => Ok(()),
            (_, _, err) => Err(format!(
                "gh issue create: {}",
                String::from_utf8_lossy(&err).trim()
            )),
        }
    }
}

type Dev<'a> = &'a dyn Fn(&[&str], Duration) -> (bool, Value);

fn cargo_dev(root: &Path) -> impl Fn(&[&str], Duration) -> (bool, Value) + '_ {
    move |args, limit| {
        let mut command = crate::cargo(root);
        command.arg("dev").args(args);
        let what = format!("cargo dev {}", args.join(" "));
        match twin::finished(command, limit, &what) {
            Err(error) => (false, json!({ "error": error })),
            Ok((status, out, err)) => match serde_json::from_slice(&out) {
                Ok(value) => (status.success(), value),
                Err(_) => {
                    let said = String::from_utf8_lossy(&err).trim().to_owned();
                    (
                        false,
                        json!({ "error": if said.is_empty() { format!("{what} printed no JSON") } else { said } }),
                    )
                }
            },
        }
    }
}

fn sequence(name: &str) -> &str {
    let base = name.rsplit('/').next().unwrap_or(name);
    base.split('-').next().unwrap_or(base)
}

fn marker(trace: &str, kind: &str) -> String {
    format!("<!-- cycling-nightly {trace} {kind} -->")
}

fn report(forge: &dyn Forge, trace: &str, kind: &str, title: &str, detail: &Value) -> Result<bool> {
    let mark = marker(trace, kind);
    if forge.filed(&mark) {
        return Ok(false);
    }
    let detail = serde_json::to_string_pretty(detail).unwrap();
    let body =
        format!("{mark}\nThe nightly pull of `{trace}` found this.\n\n```json\n{detail}\n```\n");
    forge.file(title, &body)?;
    Ok(true)
}

fn nightly(state_path: &Path, dev: Dev, forge: &dyn Forge) -> Result<Value> {
    let (listed_ok, listed) = dev(&["store", "list", TRACES], LIST_LIMIT);
    let Some(listed) = listed.as_array().filter(|_| listed_ok) else {
        let why = listed["error"]
            .as_str()
            .map_or(listed.to_string(), str::to_owned);
        return Ok(json!({ "skipped": format!("the device did not list its traces: {why}") }));
    };
    let mut state: Value = std::fs::read_to_string(state_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({}));
    let mut names: Vec<&str> = listed
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    names.sort_by_key(|name| sequence(name).to_owned());
    names.pop();
    let last = state["last"].as_str().map(str::to_owned);
    let fresh = names.into_iter().filter(|name| {
        last.as_deref()
            .is_none_or(|last| sequence(name) > sequence(last))
    });
    let (mut pulled, mut filed) = (Vec::new(), Vec::new());
    for name in fresh {
        let base = name.rsplit('/').next().unwrap_or(name);
        let (_, result) = dev(&["trace", "pull", base, "--json"], PULL_LIMIT);
        if let Some(error) = result.get("error") {
            pulled.push(json!({"trace": name, "error": error}));
            break;
        }
        let faithful = result["faithful"].clone();
        if faithful["ok"] == false {
            let title = format!("Nightly: {name} does not replay faithfully");
            if report(forge, name, "divergence", &title, &faithful)? {
                filed.push(format!("{name} divergence"));
            }
        }
        pulled.push(json!({"trace": name, "path": result["path"], "faithful": faithful}));
        state["last"] = json!(name);
        std::fs::create_dir_all(state_path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(state_path, state.to_string())
            .map_err(|e| format!("{}: {e}", state_path.display()))?;
    }
    if !pulled.is_empty() {
        let count = pulled.len().to_string();
        let (_, replayed) = dev(
            &["trace", "corpus", "--last", &count, "--json"],
            CORPUS_LIMIT,
        );
        for result in replayed["replayed"].as_array().into_iter().flatten() {
            if result["verdict"] != "broken" {
                continue;
            }
            let trace = result["trace"].as_str().unwrap_or_default();
            let file = Path::new(trace)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            if report(
                forge,
                trace,
                "broken",
                &format!("Nightly: VANA breaks on {file}"),
                result,
            )? {
                filed.push(format!("{trace} broken"));
            }
        }
    }
    Ok(json!({"pulled": pulled, "filed": filed}))
}

fn units(primary: &Path, nix: &str, host: Option<&str>) -> [(String, String); 2] {
    let environment = host.map_or(String::new(), |host| {
        format!("Environment=CYCLING_DEVICE_HOST={host}\n")
    });
    let service = format!(
        "[Unit]\nDescription=cycling nightly: pull the day's rides and check them\n\n\
         [Service]\nType=oneshot\nWorkingDirectory={dir}\n\
         ExecStart={nix} develop {dir} --command cargo dev trace nightly\n{environment}Nice=19\n",
        dir = primary.display()
    );
    let timer = "[Unit]\nDescription=cycling nightly at 03:00\n\n\
                 [Timer]\nOnCalendar=*-*-* 03:00:00\nPersistent=true\n\n\
                 [Install]\nWantedBy=timers.target\n";
    [
        (format!("{UNIT}.service"), service),
        (format!("{UNIT}.timer"), timer.into()),
    ]
}

fn install(primary: &Path) -> Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or("neither XDG_CONFIG_HOME nor HOME is set")?;
    let directory = config.join("systemd/user");
    std::fs::create_dir_all(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    let nix = Command::new("sh")
        .args(["-c", "command -v nix"])
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "nix".into());
    let host = crate::remote::host();
    for (name, text) in units(primary, &nix, host.as_deref()) {
        let path = directory.join(name);
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    for args in [
        &["--user", "daemon-reload"][..],
        &["--user", "enable", "--now", &format!("{UNIT}.timer")],
    ] {
        let mut command = Command::new("systemctl");
        command.args(args);
        let (status, _, err) = twin::finished(command, FORGE_LIMIT, "systemctl")?;
        if !status.success() {
            return Err(format!(
                "systemctl {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&err).trim()
            ));
        }
    }
    Ok(directory)
}

pub fn run(root: &Path, mut args: Args) -> Result<ExitCode> {
    let installing = args.take_flag("install");
    let as_json = args.take_flag("json");
    args.done()?;
    let primary = firmware_build::main_checkout(root);
    if installing {
        println!("installed {UNIT}.timer in {}", install(&primary)?.display());
        return Ok(ExitCode::SUCCESS);
    }
    let state = primary.join(".local/nightly/state.json");
    let result = nightly(&state, &cargo_dev(root), &Gh(primary.clone()))?;
    match as_json {
        true => println!("{result}"),
        false => println!("{}", serde_json::to_string_pretty(&result).unwrap()),
    }
    let filed = result["filed"]
        .as_array()
        .is_some_and(|filed| !filed.is_empty());
    Ok(if filed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Filed(RefCell<Vec<String>>);

    impl Forge for Filed {
        fn filed(&self, mark: &str) -> bool {
            self.0.borrow().iter().any(|body| body.contains(mark))
        }

        fn file(&self, _: &str, body: &str) -> Result<()> {
            self.0.borrow_mut().push(body.into());
            Ok(())
        }
    }

    fn device(asked: &RefCell<Vec<String>>) -> impl Fn(&[&str], Duration) -> (bool, Value) + '_ {
        move |args, _| {
            asked.borrow_mut().push(args.join(" "));
            match args {
                ["store", "list", _] => (
                    true,
                    json!([{"name": "traces/0003-c.trace"}, {"name": "traces/0001-a.trace"}, {"name": "traces/0002-b.trace"}]),
                ),
                ["trace", "pull", name, "--json"] => {
                    let ok = *name != "0002-b.trace";
                    (
                        true,
                        json!({"path": format!(".local/traces/{name}"), "faithful": {"ok": ok}}),
                    )
                }
                ["trace", "corpus", ..] => (
                    true,
                    json!({"replayed": [{"trace": "/t/0002-b.trace", "verdict": "broken", "detail": "overflow"}]}),
                ),
                _ => panic!("asked {args:?}"),
            }
        }
    }

    #[test]
    fn each_new_ride_but_the_one_recording_is_pulled_once_and_each_failure_files_one_issue() {
        let dir = std::env::temp_dir().join(format!("nightly-test-{}", crate::nanos()));
        let state = dir.join("nightly/state.json");
        let asked = RefCell::new(Vec::new());
        let forge = Filed::default();
        let first = nightly(&state, &device(&asked), &forge).unwrap();
        assert_eq!(
            first["filed"],
            json!(["traces/0002-b.trace divergence", "/t/0002-b.trace broken"])
        );
        assert_eq!(
            asked.borrow()[1..],
            [
                "trace pull 0001-a.trace --json",
                "trace pull 0002-b.trace --json",
                "trace corpus --last 2 --json"
            ],
            "the newest, still recording, is left out"
        );
        assert_eq!(
            std::fs::read_to_string(&state).unwrap(),
            r#"{"last":"traces/0002-b.trace"}"#
        );

        asked.borrow_mut().clear();
        let again = nightly(&state, &device(&asked), &forge).unwrap();
        assert_eq!(again, json!({"pulled": [], "filed": []}));
        assert_eq!(*asked.borrow(), ["store list traces/"]);
        assert_eq!(forge.0.borrow().len(), 2, "each failure is filed once");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_device_that_lists_nothing_skips_the_night() {
        let silent = |_: &[&str], _| (false, json!({"error": "no C606 answered"}));
        let skipped = nightly(
            Path::new("/nonexistent/state.json"),
            &silent,
            &Filed::default(),
        )
        .unwrap();
        assert_eq!(
            skipped,
            json!({"skipped": "the device did not list its traces: no C606 answered"})
        );
    }

    #[test]
    fn the_timer_runs_the_nightly_at_three_on_the_device_host() {
        let [(service_name, service), (timer_name, timer)] =
            units(Path::new("/home/p/cycling"), "/nix/bin/nix", Some("pi"));
        assert_eq!(
            [service_name.as_str(), timer_name.as_str()],
            ["cycling-nightly.service", "cycling-nightly.timer"]
        );
        assert!(service.contains(
            "ExecStart=/nix/bin/nix develop /home/p/cycling --command cargo dev trace nightly\n"
        ));
        assert!(service.contains("Environment=CYCLING_DEVICE_HOST=pi\n"));
        assert!(timer.contains("OnCalendar=*-*-* 03:00:00\n"));
    }
}
