use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use sha2::{Digest, Sha256};

use crate::{Paths, Result, layout::hex};

const LOCAL_ONLY: &[&str] = &[
    "CYCLING_DEVICE_HOST",
    "CYCLING_DEVICE_CHECKOUT",
    "CYCLING_ESP_TOOLCHAIN",
    "CYCLING_FW_TARGET_ROOT",
    "CYCLING_IMAGE_DIR",
    "CYCLING_FLASHER",
    "CYCLING_REMOTE_TOKEN",
    "CYCLING_REMOTE_DIR",
    "CYCLING_REMOTE_RELAY",
];
const NOT_RETURNED: &[&str] = &[
    ".local/cycling.bin",
    ".local/cycling.elf",
    ".local/firmware*",
    ".local/remote/*",
    ".local/verify/*",
    ".local/sim/*",
    ".local/usb.lock",
    ".local/.remote-stamp-*",
    ".local/remote-input/*",
];

pub fn host() -> Option<String> {
    std::env::var("CYCLING_DEVICE_HOST")
        .ok()
        .filter(|host| !host.is_empty())
}

fn git(root: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .map_err(|error| format!("git: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn snapshot(root: &Path) -> Result<String> {
    let head = git(root, &["rev-parse", "HEAD"], &[])?;
    let index = std::env::temp_dir().join(format!("cycling-device-index-{}", crate::nanos()));
    let index = index.display().to_string();
    let env = [("GIT_INDEX_FILE", index.as_str())];
    let tree = (|| {
        git(root, &["read-tree", "HEAD"], &env)?;
        git(root, &["add", "-A"], &env)?;
        git(root, &["write-tree"], &env)
    })();
    let _ = std::fs::remove_file(&index);
    let tree = tree?;
    if tree == git(root, &["rev-parse", "HEAD^{tree}"], &[])? {
        return Ok(head);
    }
    let date = git(root, &["show", "-s", "--format=%cI", "HEAD"], &[])?;
    let env = [
        ("GIT_AUTHOR_DATE", date.as_str()),
        ("GIT_COMMITTER_DATE", date.as_str()),
    ];
    let message = "device task snapshot";
    git(
        root,
        &["commit-tree", &tree, "-p", &head, "-m", message],
        &env,
    )
}

fn ssh_options() -> Vec<String> {
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|dir| Path::new(dir).is_dir())
        .unwrap_or_else(|| "/tmp".into());
    [
        "-o",
        "BatchMode=yes",
        "-o",
        "ControlMaster=auto",
        "-o",
        &format!("ControlPath={runtime}/cycling-ssh-%C"),
        "-o",
        "ControlPersist=300",
    ]
    .map(str::to_owned)
    .to_vec()
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|name| name.trim().to_owned())
        .unwrap_or_else(|_| "host".into())
}

fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c))
    {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

fn status(command: &mut Command) -> Result<i32> {
    let status = command
        .status()
        .map_err(|error| format!("{command:?}: {error}"))?;
    Ok(status.code().unwrap_or(1))
}

struct Plan<'a> {
    host: &'a str,
    checkout: &'a str,
    worktree: &'a str,
    sha: &'a str,
    task: &'a str,
    args: &'a [String],
    send: Option<Vec<u8>>,
    interactive: bool,
}

impl Plan<'_> {
    fn script(&self, marker: &str) -> String {
        let settings: Vec<String> = std::env::vars()
            .filter(|(name, _)| {
                name.starts_with("CYCLING_") && !LOCAL_ONLY.contains(&name.as_str())
            })
            .map(|(name, value)| format!("{name}={}", quote(&value)))
            .collect();
        let command: Vec<String> = ["cargo", "dev", self.task]
            .into_iter()
            .map(str::to_owned)
            .chain(self.args.iter().cloned())
            .map(|word| quote(&word))
            .collect();
        let (checkout, worktree, sha) = (self.checkout, self.worktree, self.sha);
        let receive = if self.send.is_some() {
            "tar -xf - -C .local || exit 1\n"
        } else {
            ""
        };
        let returned = if self.interactive {
            String::new()
        } else {
            let excluded: Vec<String> = NOT_RETURNED
                .iter()
                .map(|pattern| format!("! -path '{pattern}'"))
                .collect();
            format!(
                "printf '\\n%s\\n' {marker}\nfind .local -newer .local/.remote-stamp-{marker} -type f {} -print0 \
                 | tar --null -T - -cf -\n",
                excluded.join(" ")
            )
        };
        format!(
            "cd ~/{checkout} || exit 1\n\
             git cat-file -e {sha}^{{commit}} 2>/dev/null || {{ printf '%s\\n' {marker}-missing; exit 1; }}\n\
             if [ -d {worktree} ]; then git -C {worktree} checkout -q -f --detach {sha} || exit 1\n\
             else git worktree add -q -f --detach {worktree} {sha} || exit 1; fi\n\
             cd {worktree} && mkdir -p .local && : > .local/.remote-stamp-{marker} || exit 1\n\
             {receive}\
             nix develop --command env {} {}{}\n\
             code=$?\n\
             {returned}\
             rm -f .local/.remote-stamp-{marker}\n\
             exit $code\n",
            settings.join(" "),
            command.join(" "),
            if self.send.is_some() {
                " < /dev/null"
            } else {
                ""
            },
        )
    }

    fn run(&self, root: &Path, options: &[String]) -> Result<Option<i32>> {
        let marker = format!("cycling-evidence-{:x}", crate::nanos());
        let mut ssh = Command::new("ssh");
        ssh.args(options);
        if self.interactive {
            ssh.arg("-t");
        }
        ssh.arg(self.host).arg(self.script(&marker));
        if self.send.is_some() {
            ssh.stdin(Stdio::piped());
        }
        if !self.interactive {
            ssh.stdout(Stdio::piped());
        }
        let mut child = ssh.spawn().map_err(|error| format!("ssh: {error}"))?;
        if let (Some(mut stdin), Some(send)) = (child.stdin.take(), self.send.clone()) {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&send);
            });
        }
        let mut evidence = Vec::new();
        let missing = format!("{marker}-missing");
        let mut lacks_snapshot = false;
        if let Some(stdout) = child.stdout.take() {
            let mut reader = BufReader::new(stdout);
            let mut out = std::io::stdout();
            let mut line = Vec::new();
            while reader
                .read_until(b'\n', &mut line)
                .map_err(|error| error.to_string())?
                > 0
            {
                if line.strip_suffix(b"\n") == Some(missing.as_bytes()) {
                    lacks_snapshot = true;
                }
                if line.strip_suffix(b"\n") == Some(marker.as_bytes()) {
                    reader
                        .read_to_end(&mut evidence)
                        .map_err(|error| error.to_string())?;
                    break;
                }
                let _ = out.write_all(&line);
                let _ = out.flush();
                line.clear();
            }
        }
        let code = child
            .wait()
            .map_err(|error| error.to_string())?
            .code()
            .unwrap_or(1);
        if lacks_snapshot {
            return Ok(None);
        }
        if self.interactive {
            let shell = format!("ssh {}", options.join(" "));
            let returned = status(
                Command::new("rsync")
                    .args(["-a", "-e", &shell])
                    .args(NOT_RETURNED.iter().map(|pattern| {
                        format!("--exclude=/{}", pattern.trim_start_matches(".local/"))
                    }))
                    .arg(format!(
                        "{}:{}/{}/.local/",
                        self.host, self.checkout, self.worktree
                    ))
                    .arg(format!("{}/", root.join(".local").display())),
            )?;
            if returned != 0 {
                eprintln!("rsync returned {returned}: some evidence may be missing here");
            }
        } else if !evidence.is_empty() {
            let mut tar = Command::new("tar")
                .args(["-xf", "-", "-C"])
                .arg(root)
                .stdin(Stdio::piped())
                .spawn()
                .map_err(|error| format!("tar: {error}"))?;
            tar.stdin
                .take()
                .unwrap()
                .write_all(&evidence)
                .map_err(|error| error.to_string())?;
            if !tar.wait().map_err(|error| error.to_string())?.success() {
                eprintln!("the evidence from {} did not unpack here", self.host);
            }
        }
        Ok(Some(code))
    }
}

/// The local files an op reads, which travel to the host's `.local/remote-input/`;
/// their arguments are rewritten to name the copies there.
fn input_files(task: &str, args: &mut Vec<String>) -> Result<Vec<std::path::PathBuf>> {
    let positional: Vec<usize> = (0..args.len())
        .filter(|&at| !args[at].starts_with("--") && (at == 0 || !takes_value(&args[at - 1])))
        .collect();
    let named: Vec<usize> = match task {
        "workout-load" | "terrain-write" | "terrain-verify" => {
            positional.into_iter().take(1).collect()
        }
        "volumes"
            if matches!(
                args.first().map(String::as_str),
                Some("terrain-write" | "terrain-verify")
            ) =>
        {
            positional.into_iter().skip(1).take(1).collect()
        }
        "files" if args.first().map(String::as_str) == Some("put") => {
            positional.into_iter().skip(2).take(1).collect()
        }
        _ => Vec::new(),
    };
    let mut flagged: Vec<usize> = Vec::new();
    if task == "harness"
        && let Some(at) = args.iter().position(|arg| arg.starts_with("--scenario="))
    {
        let file = args[at]["--scenario=".len()..].to_owned();
        args[at] = "--scenario".into();
        args.insert(at + 1, file);
    }
    if task == "harness"
        && let Some(at) = args.iter().position(|arg| arg == "--scenario")
        && at + 1 < args.len()
    {
        flagged.push(at + 1);
    }
    if task == "ble-http" {
        flagged
            .extend((0..args.len()).filter(|&at| args[at].len() > 1 && args[at].starts_with('@')));
    }
    let mut files = Vec::new();
    for at in named.into_iter().chain(flagged) {
        let body = args[at].starts_with('@');
        if body {
            args[at].remove(0);
        }
        let path = Path::new(&args[at])
            .canonicalize()
            .map_err(|error| format!("{}: {error}", args[at]))?;
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if files
            .iter()
            .any(|file: &std::path::PathBuf| file.file_name() == path.file_name())
        {
            return Err(format!("two input files are named {name}"));
        }
        args[at] = format!("{}.local/remote-input/{name}", if body { "@" } else { "" });
        files.push(path);
    }
    Ok(files)
}

fn takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--tag"
            | "--scenario"
            | "--output"
            | "--medium"
            | "--format"
            | "--press"
            | "--setup"
            | "--scale"
            | "--count"
            | "--seed"
            | "--idle-s"
            | "--settle-ms"
            | "--start-utc-ms"
    )
}

pub fn run(paths: &Paths, task: &str, args: &[String]) -> Result<ExitCode> {
    let host = host()
        .ok_or("CYCLING_DEVICE_HOST is not set: run the task on the machine with the device")?;
    let root = &paths.root;
    let checkout =
        std::env::var("CYCLING_DEVICE_CHECKOUT").unwrap_or_else(|_| "projects/cycling".into());
    let mut task = task.to_owned();
    let mut args = args.to_vec();
    if task == "build" {
        return Err(
            "run cargo dev flash: it builds here and flashes there; build is not a device task"
                .into(),
        );
    }
    if task == "flash" || task == "flash-maintenance" {
        let mut build = crate::cargo(root);
        build.args(["dev", "build"]);
        let before = args.len();
        args.retain(|arg| arg != "--release");
        if args.len() != before {
            build.arg("--release");
        }
        if task == "flash-maintenance" {
            build.args(["--variant", "maintenance"]);
        }
        if status(&mut build)? != 0 {
            return Err("the firmware build failed".into());
        }
        task = "flash-image".into();
    }
    let inputs = input_files(&task, &mut args)?;
    let send = if !inputs.is_empty() {
        let mut tar = Command::new("tar");
        tar.args(["-cf", "-", "--transform=s|^|remote-input/|"]);
        for input in &inputs {
            tar.arg("-C")
                .arg(input.parent().unwrap())
                .arg(input.file_name().unwrap());
        }
        let out = tar.output().map_err(|error| format!("tar: {error}"))?;
        if !out.status.success() {
            return Err(format!(
                "the input files did not pack: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Some(out.stdout)
    } else if task == "flash-image" {
        // An --image names a file here: it travels as the host's .local/cycling.bin.
        let image = match args.iter().position(|arg| arg == "--image") {
            Some(at) if at + 1 < args.len() => Some(args.drain(at..=at + 1).nth(1).unwrap()),
            Some(_) => return Err("--image needs a value".into()),
            None => args
                .iter()
                .position(|arg| arg.starts_with("--image="))
                .map(|at| args.remove(at)["--image=".len()..].to_owned()),
        };
        let mut tar = Command::new("tar");
        tar.args(["-cf", "-"]);
        match &image {
            Some(image) => {
                let image = Path::new(image)
                    .canonicalize()
                    .map_err(|error| format!("{image}: {error}"))?;
                let name = image.file_name().unwrap().to_string_lossy().into_owned();
                tar.arg("-C")
                    .arg(image.parent().unwrap())
                    .arg(format!("--transform=s|^{name}$|cycling.bin|"))
                    .arg(&name);
            }
            None => {
                tar.arg("-C")
                    .arg(root.join(".local"))
                    .args(["cycling.bin", "cycling.elf"]);
            }
        }
        let out = tar.output().map_err(|error| format!("tar: {error}"))?;
        if !out.status.success() {
            return Err(format!(
                "no image to send: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Some(out.stdout)
    } else {
        None
    };
    // SAFETY: isatty only inspects the descriptor.
    let tty = unsafe { libc::isatty(0) } == 1;
    let interactive = tty
        && ((task == "terminal" && args.iter().all(|arg| arg.starts_with("--")))
            || (task == "stock" && !args.iter().any(|arg| arg == "--confirm-restore")));
    let sha = snapshot(root)?;
    let me = hostname();
    let digest = hex(&Sha256::digest(
        format!("{me}:{}", root.display()).as_bytes(),
    ));
    let slot = format!("{me}-{}", &digest[..10]);
    let worktree = format!(".local/remote/{slot}");
    eprintln!("device task {task} on {host} at {}", &sha[..12]);
    let options = ssh_options();
    let plan = Plan {
        host: &host,
        checkout: &checkout,
        worktree: &worktree,
        sha: &sha,
        task: &task,
        args: &args,
        send,
        interactive,
    };
    let push = || -> Result<()> {
        let shell = format!("ssh {}", options.join(" "));
        let pushed = status(
            Command::new("git")
                .current_dir(root)
                .env("GIT_SSH_COMMAND", &shell)
                .args(["push", "-q", "-f", &format!("{host}:{checkout}")])
                .arg(format!("{sha}:refs/remote-device/{slot}")),
        )?;
        if pushed != 0 {
            return Err(format!("git push to {host}:{checkout} failed"));
        }
        Ok(())
    };
    // An interactive run's output goes to the tty, unread here: check for the snapshot first.
    if interactive {
        let has = status(Command::new("ssh").args(&options).arg(&host).arg(format!(
            "cd ~/{checkout} && git cat-file -e {sha}^{{commit}}"
        )))?;
        if has != 0 {
            push()?;
        }
    }
    let code = match plan.run(root, &options)? {
        Some(code) => code,
        None => {
            push()?;
            plan.run(root, &options)?
                .ok_or("the host still lacks the snapshot after the push")?
        }
    };
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ble_http_body_file_travels_to_the_host() {
        let dir = std::env::temp_dir().join(format!("remote-input-{}", crate::nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let body = dir.join("wifi.json");
        std::fs::write(&body, "{}").unwrap();
        let mut args: Vec<String> = [
            "PUT",
            "/api/wifi",
            &format!("@{}", body.display()),
            "GET",
            "/api/status",
        ]
        .map(str::to_owned)
        .into();
        let files = input_files("ble-http", &mut args).unwrap();
        assert_eq!(files, [body.canonicalize().unwrap()]);
        assert_eq!(
            args,
            [
                "PUT",
                "/api/wifi",
                "@.local/remote-input/wifi.json",
                "GET",
                "/api/status"
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
