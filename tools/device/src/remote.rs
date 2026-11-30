//! Run a device task on the machine the C606 is plugged into.
//!
//! `CYCLING_DEVICE_HOST` names that machine's ssh alias. This checkout,
//! uncommitted and untracked files included, is snapshotted as a commit and
//! checked out in a worktree of the host's primary checkout, so its lock,
//! backup and safety rules are the ones that guard the device. `flash` and
//! `flash-maintenance` build here and send only the image.
//!
//! One ssh round trip runs a task: the snapshot is pushed only when the host
//! lacks it, the image travels on stdin, and the `.local` evidence the task
//! wrote comes back as a tar after its output, to the same paths here.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use sha2::{Digest, Sha256};

use crate::{Paths, Result, layout::hex};

/// Settings that describe this machine, not the task.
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
/// Build products stay where they were built; the host keeps its own private state.
const NOT_RETURNED: &[&str] = &[
    ".local/cycling.bin",
    ".local/cycling.elf",
    ".local/firmware*",
    ".local/remote/*",
    ".local/verify/*",
    ".local/sim/*",
    ".local/usb.lock",
    ".local/.remote-stamp-*",
];
/// The host script's exit status when it lacks the snapshot.
const MISSING: i32 = 97;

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

/// A commit of the working tree as it is now, untracked files included. The
/// same tree on the same HEAD makes the same commit, so a host that already
/// has it needs no push.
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

/// One shared ssh connection per host: each new handshake costs seconds.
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
    /// A tar of build products to unpack into the worktree's `.local` first.
    send: Option<Vec<u8>>,
    /// The task talks to a person: a tty, and the evidence comes back by rsync.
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
             git cat-file -e {sha}^{{commit}} 2>/dev/null || exit {MISSING}\n\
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
            // The image arrived on stdin; the task itself reads nothing from it.
            if self.send.is_some() {
                " < /dev/null"
            } else {
                ""
            },
        )
    }

    /// Run the script once; Ok(None) when the host lacks the snapshot.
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
            // A host that lacks the snapshot exits before it reads: ignore a broken pipe.
            std::thread::spawn(move || {
                let _ = stdin.write_all(&send);
            });
        }
        let mut evidence = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let mut reader = BufReader::new(stdout);
            let mut out = std::io::stdout();
            let mut line = Vec::new();
            while reader
                .read_until(b'\n', &mut line)
                .map_err(|error| error.to_string())?
                > 0
            {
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
        if code == MISSING {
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

pub fn run(paths: &Paths, task: &str, args: &[String]) -> Result<ExitCode> {
    let host = host()
        .ok_or("CYCLING_DEVICE_HOST is not set: run the task on the machine with the device")?;
    let root = &paths.root;
    let checkout =
        std::env::var("CYCLING_DEVICE_CHECKOUT").unwrap_or_else(|_| "projects/cycling".into());
    if task == "trace" {
        // A trace is copied on the host and judged here, against this
        // machine's archived builds: the Python remote owns that until D2.
        let code = status(
            Command::new("cycling")
                .current_dir(root)
                .arg("device")
                .arg(task)
                .args(args),
        )?;
        return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
    }
    let mut task = task.to_owned();
    if task == "build" {
        return Err(
            "run cargo dev flash: it builds here and flashes there; build is not a device task"
                .into(),
        );
    }
    if task == "flash" || task == "flash-maintenance" {
        // Build here, where the toolchain and caches are; the host only writes the image.
        let mut build = crate::cargo(root);
        build.args(["dev", "build"]);
        if task == "flash-maintenance" {
            build.args(["--variant", "maintenance"]);
        }
        if status(&mut build)? != 0 {
            return Err("the firmware build failed".into());
        }
        task = "flash-image".into();
    }
    let send = if task == "flash-image" {
        let out = Command::new("tar")
            .arg("-cf")
            .arg("-")
            .arg("-C")
            .arg(root.join(".local"))
            .args(["cycling.bin", "cycling.elf"])
            .output()
            .map_err(|error| format!("tar: {error}"))?;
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
        args,
        send,
        interactive,
    };
    let code = match plan.run(root, &options)? {
        Some(code) => code,
        None => {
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
            plan.run(root, &options)?
                .ok_or("the host still lacks the snapshot after the push")?
        }
    };
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}
