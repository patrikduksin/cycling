use std::io::{BufRead as _, BufReader, IsTerminal as _, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread::JoinHandle;
use std::time::Duration;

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

const TAILNET_INTERFACE: &str = "tailscale0";

fn tailnet_address() -> Result<Ipv4Addr> {
    let mut found = None;
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list that freeifaddrs releases; each ifa_name is
    // a C string and each ifa_addr is null or points at a sockaddr of the family
    // it names.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return Err(format!("getifaddrs: {}", std::io::Error::last_os_error()));
        }
        let mut entry = list;
        while !entry.is_null() {
            let addr = (*entry).ifa_addr;
            let name = std::ffi::CStr::from_ptr((*entry).ifa_name);
            if name.to_bytes() == TAILNET_INTERFACE.as_bytes()
                && !addr.is_null()
                && i32::from((*addr).sa_family) == libc::AF_INET
            {
                found = Some(Ipv4Addr::from(u32::from_be(
                    (*addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr,
                )));
            }
            entry = (*entry).ifa_next;
        }
        libc::freeifaddrs(list);
    }
    found.ok_or_else(|| {
        format!(
            "no IPv4 address on {TAILNET_INTERFACE}: the device host sends files back over \
             Tailscale, so connect this machine to the tailnet"
        )
    })
}

#[derive(Debug, PartialEq)]
enum Returned {
    Unpacked,
    NothingCame,
}

struct FileReturn {
    address: SocketAddrV4,
    token: String,
    listener: TcpListener,
    receiver: JoinHandle<Result<Returned>>,
}

impl FileReturn {
    fn open(ip: Ipv4Addr, into: &Path) -> Result<Self> {
        let listener =
            TcpListener::bind((ip, 0)).map_err(|error| format!("listen on {ip}: {error}"))?;
        let SocketAddr::V4(address) = listener.local_addr().map_err(|e| e.to_string())? else {
            unreachable!("bound to an IPv4 address")
        };
        let mut random = [0u8; 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut urandom| urandom.read_exact(&mut random))
            .map_err(|error| format!("/dev/urandom: {error}"))?;
        let token = hex(&random);
        let accepting = listener.try_clone().map_err(|e| e.to_string())?;
        let receiver = std::thread::spawn({
            let (token, into) = (token.clone(), into.to_owned());
            move || receive(&accepting, &token, &into)
        });
        Ok(Self {
            address,
            token,
            listener,
            receiver,
        })
    }

    fn host_script(&self, new_files: &str, kept: &str) -> String {
        let (ip, port, token) = (self.address.ip(), self.address.port(), &self.token);
        format!(
            "if [ -n \"$({new_files} -print -quit)\" ]; then\n\
             if timeout 10 bash -c ': </dev/tcp/{ip}/{port}'; then\n\
             {{ printf '%s\\n' {token} >&3 && read -r -t 10 ack <&3 && [ \"$ack\" = ok ] \
             && {new_files} -print0 | tar --null -T - -cf - >&3; }} 3<>/dev/tcp/{ip}/{port}\n\
             else [ $? -ne 124 ] || printf 'no answer from {ip}:{port} in 10 s\\n' >&2; false; fi \
             || {{ printf 'the files did not come back to {ip}:{port}; they stay in %s\\n' {kept} >&2; \
             [ $code -ne 0 ] || code=1; }}\n\
             fi\n"
        )
    }

    fn finish(self) -> Result<Returned> {
        // SAFETY: shutdown only changes the state of a socket this struct owns.
        // On a listening socket it wakes the receiver's accept with an error;
        // a connection it already accepted is not touched.
        unsafe { libc::shutdown(self.listener.as_raw_fd(), libc::SHUT_RDWR) };
        self.receiver
            .join()
            .unwrap_or_else(|_| Err("the receiver panicked".into()))
    }
}

fn receive(listener: &TcpListener, token: &str, into: &Path) -> Result<Returned> {
    let expected = format!("{token}\n");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            return Ok(Returned::NothingCame);
        };
        let mut offered = vec![0; expected.len()];
        let opened = stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .and_then(|()| stream.read_exact(&mut offered));
        if opened.is_err() || offered != expected.as_bytes() {
            continue;
        }
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .and_then(|()| stream.write_all(b"ok\n"))
            .map_err(|error| error.to_string())?;
        // Drain the sender's final record padding before closing the pipe.
        let mut tar = Command::new("tar")
            .args(["--ignore-zeros", "-xf", "-", "-C"])
            .arg(into)
            .arg(".local")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|error| format!("tar: {error}"))?;
        let copied = std::io::copy(&mut stream, tar.stdin.as_mut().unwrap());
        drop(tar.stdin.take());
        let unpacked = tar.wait().map_err(|error| error.to_string())?;
        copied.map_err(|error| format!("the stream broke: {error}"))?;
        return if unpacked.success() {
            Ok(Returned::Unpacked)
        } else {
            Err("tar could not unpack it".into())
        };
    }
    Ok(Returned::NothingCame)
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
    tailnet: Ipv4Addr,
    outputs: &'a [RemoteOutput],
}

impl Plan<'_> {
    fn has_snapshot(&self, options: &[String]) -> Result<bool> {
        let (checkout, sha) = (self.checkout, self.sha);
        let probe = format!("cd ~/{checkout} && git cat-file -e {sha}^{{commit}} 2>/dev/null");
        let code = status(
            Command::new("ssh")
                .arg("-n")
                .args(options)
                .arg(self.host)
                .arg(probe),
        )?;
        Ok(code == 0)
    }

    fn script(&self, marker: &str, back: &FileReturn) -> String {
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
        let excluded: Vec<String> = NOT_RETURNED
            .iter()
            .map(|pattern| format!("! -path '{pattern}'"))
            .collect();
        let new_files = format!(
            "find .local -newer .local/.remote-stamp-{marker} -type f {}",
            excluded.join(" ")
        );
        let returned = back.host_script(&new_files, &format!("~/{checkout}/{worktree}/.local"));
        let shell = if self.task == "backtrace" {
            "."
        } else {
            ".#device"
        };
        format!(
            "cd ~/{checkout} || exit 1\n\
             git cat-file -e {sha}^{{commit}} 2>/dev/null || {{ printf '%s\\n' {marker}-missing; exit 1; }}\n\
             if [ -d {worktree} ]; then git -C {worktree} checkout -q -f --detach {sha} || exit 1\n\
             else git worktree add -q -f --detach {worktree} {sha} || exit 1; fi\n\
             cd {worktree} && rm -rf .local/remote-output && mkdir -p .local/remote-output && : > .local/.remote-stamp-{marker} || exit 1\n\
             {receive}\
             nix develop {shell} --command env {} {}{}\n\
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
        let back = FileReturn::open(self.tailnet, root)?;
        let mut ssh = Command::new("ssh");
        ssh.args(options);
        if self.interactive {
            ssh.arg("-t");
        }
        ssh.arg(self.host)
            .arg(format!("bash -c {}", quote(&self.script(&marker, &back))));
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
                    line.clear();
                    continue;
                }
                let _ = match std::str::from_utf8(&line) {
                    Ok(text) => out.write_all(
                        self.outputs
                            .iter()
                            .fold(text.to_owned(), |text, output| output.show_asked(&text))
                            .as_bytes(),
                    ),
                    Err(_) => out.write_all(&line),
                };
                let _ = out.flush();
                line.clear();
            }
        }
        let code = child
            .wait()
            .map_err(|error| error.to_string())?
            .code()
            .unwrap_or(1);
        let returned = back.finish();
        if lacks_snapshot {
            return Ok(None);
        }
        if let Err(error) = returned {
            eprintln!("the files from {} did not unpack here: {error}", self.host);
            return Ok(Some(if code == 0 { 1 } else { code }));
        }
        Ok(Some(code))
    }
}

/// The local files an op reads, which travel to the host's `.local/remote-input/`;
/// their arguments are rewritten to name the copies there.
fn input_files(task: &str, args: &mut Vec<String>) -> Result<Vec<std::path::PathBuf>> {
    match task {
        "files" => split_value(args, "--export"),
        "harness" => split_value(args, "--scenario"),
        _ => {}
    }
    let positional = positional(args);
    let named: Vec<usize> = match task {
        "workout-load" => positional.into_iter().take(1).collect(),
        "files" if args.first().map(String::as_str) == Some("put") => {
            positional.into_iter().skip(2).take(1).collect()
        }
        _ => Vec::new(),
    };
    let mut flagged: Vec<usize> = Vec::new();
    if task == "files" {
        flagged.extend((1..args.len()).filter(|&at| args[at - 1] == "--export"));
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

#[derive(Debug, PartialEq)]
struct RemoteOutput {
    written: String,
    asked: PathBuf,
}

impl RemoteOutput {
    fn show_asked(&self, json: &str) -> String {
        let escaped = |path: &str| serde_json::Value::from(path).to_string();
        let (written, asked) = (
            escaped(&self.written),
            escaped(&self.asked.to_string_lossy()),
        );
        json.replace(&written[1..written.len() - 1], &asked[1..asked.len() - 1])
    }
}

fn output_files(root: &Path, task: &str, args: &mut Vec<String>) -> Result<Vec<RemoteOutput>> {
    split_value(args, "--output");
    let mut named: Vec<usize> = match (task, args.first().map(String::as_str)) {
        ("files", Some("get")) => positional(args).into_iter().skip(2).take(1).collect(),
        ("screenshot", _) => positional(args).into_iter().take(1).collect(),
        _ => Vec::new(),
    };
    named.extend((1..args.len()).filter(|&at| args[at - 1] == "--output"));
    let run = crate::nanos();
    let mut outputs = Vec::new();
    for at in named {
        let asked =
            std::path::absolute(&args[at]).map_err(|error| format!("{}: {error}", args[at]))?;
        let inside = asked
            .strip_prefix(root)
            .ok()
            .map(|inside| inside.to_string_lossy().into_owned())
            .filter(|inside| {
                inside.starts_with(".local/")
                    && !NOT_RETURNED
                        .iter()
                        .any(|kept| inside.starts_with(kept.trim_end_matches('*')))
            });
        if let Some(inside) = inside {
            args[at] = inside;
            continue;
        }
        refuse_directory(&asked)?;
        let name = asked
            .file_name()
            .ok_or_else(|| format!("{}: names no file", args[at]))?;
        let written = format!(
            ".local/remote-output/{run:x}-{}-{}",
            outputs.len(),
            name.to_string_lossy()
        );
        args[at] = written.clone();
        outputs.push(RemoteOutput { written, asked });
    }
    Ok(outputs)
}

fn refuse_directory(path: &Path) -> Result<()> {
    if path.is_dir() {
        return Err(format!("{}: a directory is already there", path.display()));
    }
    Ok(())
}

fn move_to(from: &Path, to: &Path) -> Result<()> {
    refuse_directory(to)?;
    let failed = |error: std::io::Error| format!("{} to {}: {error}", from.display(), to.display());
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if from.is_dir() {
        std::fs::create_dir_all(to).map_err(failed)?;
        for entry in std::fs::read_dir(from).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            move_to(&entry.path(), &to.join(entry.file_name()))?;
        }
        std::fs::remove_dir(from).map_err(failed)
    } else {
        std::fs::copy(from, to).map_err(failed)?;
        std::fs::remove_file(from).map_err(failed)
    }
}

/// Rewrite `FLAG=VALUE` as `FLAG VALUE`, so the value is a word of its own.
fn split_value(args: &mut Vec<String>, flag: &str) {
    let prefix = format!("{flag}=");
    while let Some(at) = args.iter().position(|arg| arg.starts_with(&prefix)) {
        let value = args[at][prefix.len()..].to_owned();
        args[at] = flag.to_owned();
        args.insert(at + 1, value);
    }
}

fn positional(args: &[String]) -> Vec<usize> {
    (0..args.len())
        .filter(|&at| !args[at].starts_with("--") && (at == 0 || !takes_value(&args[at - 1])))
        .collect()
}

fn takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--tag"
            | "--device"
            | "--port"
            | "--timeout"
            | "--elf"
            | "--scenario"
            | "--output"
            | "--export"
            | "--vana"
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

fn reads_stdin(task: &str, args: &[String]) -> bool {
    match task {
        "ble-http" => args.iter().any(|arg| arg == "--companion"),
        "terminal" | "backtrace" => positional(args).is_empty(),
        "stock" => !args.iter().any(|arg| arg == "--confirm-restore"),
        _ => false,
    }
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
    if task == "flash" {
        let mut build = crate::cargo(root);
        build.args(["dev", "build"]);
        let before = args.len();
        args.retain(|arg| arg != "--release");
        if args.len() != before {
            build.arg("--release");
        }
        if status(&mut build)? != 0 {
            return Err("the firmware build failed".into());
        }
        task = "flash-image".into();
    }
    if task == "screenshot" {
        crate::ops::vana_commands(&mut crate::Args {
            words: args.clone(),
        })?;
    }
    let tailnet = tailnet_address()?;
    let inputs = input_files(&task, &mut args)?;
    let outputs = output_files(root, &task, &mut args)?;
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
    let input = reads_stdin(&task, &args);
    let interactive =
        input && matches!(task.as_str(), "terminal" | "stock") && std::io::stdin().is_terminal();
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
        tailnet,
        outputs: &outputs,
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
    if input && !plan.has_snapshot(&options)? {
        push()?;
    }
    let code = match plan.run(root, &options)? {
        Some(code) => code,
        None => {
            push()?;
            plan.run(root, &options)?
                .ok_or("the host still lacks the snapshot after the push")?
        }
    };
    for output in &outputs {
        let returned = root.join(&output.written);
        if returned.exists() {
            move_to(&returned, &output.asked)?;
            eprintln!("saved {}", output.asked.display());
        }
    }
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}-{}", crate::nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_terminal_pipe_needs_the_snapshot_before_ssh_reads_stdin() {
        assert!(reads_stdin("terminal", &[]));
        let flags = ["--device", "desk", "--timeout", "4"].map(str::to_owned);
        assert!(reads_stdin("terminal", &flags));
        assert!(!reads_stdin("terminal", &["INFO".into()]));
        assert!(reads_stdin("backtrace", &["--elf=dev.elf".into()]));
        assert!(!reads_stdin("backtrace", &["one.log".into()]));
        assert!(reads_stdin("stock", &[]));
        assert!(!reads_stdin("stock", &["--confirm-restore".into()]));
    }

    #[test]
    fn only_a_companion_pipe_needs_the_ble_snapshot_before_ssh_reads_stdin() {
        let args = ["--usb-pair", "--companion", "--mtu", "23"].map(str::to_owned);
        assert!(reads_stdin("ble-http", &args));
        assert!(!reads_stdin(
            "ble-http",
            &["--usb-pair".into(), "GET".into(), "/".into()]
        ));
    }

    #[test]
    fn a_ble_http_body_file_travels_to_the_host() {
        let dir = scratch("remote-input");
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

    #[test]
    fn a_put_file_and_a_clears_export_travel_to_the_host() {
        let dir = scratch("remote-files");
        std::fs::write(dir.join("today.vw"), "w").unwrap();
        std::fs::create_dir(dir.join("1234")).unwrap();
        let local = |name: &str| dir.join(name).display().to_string();
        let mut put: Vec<String> =
            ["put".into(), "workouts/today.vw".into(), local("today.vw")].into();
        assert_eq!(input_files("files", &mut put).unwrap().len(), 1);
        assert_eq!(put[2], ".local/remote-input/today.vw");
        let mut rm: Vec<String> = [
            "rm".into(),
            "rides/".into(),
            "--export".into(),
            local("1234"),
        ]
        .into();
        assert_eq!(
            input_files("files", &mut rm).unwrap(),
            [dir.join("1234").canonicalize().unwrap()]
        );
        assert_eq!(rm, ["rm", "rides/", "--export", ".local/remote-input/1234"]);
        let mut joined: Vec<String> = [
            "rm".into(),
            "rides/".into(),
            format!("--export={}", local("1234")),
        ]
        .into();
        assert_eq!(input_files("files", &mut joined).unwrap().len(), 1);
        assert_eq!(joined, rm);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_host_sends_only_local_files_back_and_only_with_the_token() {
        let dir = scratch("remote-return");
        let (host, here) = (dir.join("host"), dir.join("here"));
        std::fs::create_dir_all(host.join(".local/traces")).unwrap();
        std::fs::create_dir_all(host.join(".cargo")).unwrap();
        std::fs::create_dir_all(&here).unwrap();
        std::fs::write(host.join(".local/traces/a.trace"), "ride").unwrap();
        std::fs::write(host.join(".cargo/config.toml"), "[build]").unwrap();
        let back = FileReturn::open(Ipv4Addr::LOCALHOST, &here).unwrap();
        std::net::TcpStream::connect(back.address)
            .unwrap()
            .write_all(b"0123456789abcdef0123456789abcdef\ntar")
            .unwrap();
        let sent = Command::new("bash")
            .current_dir(&host)
            .env("TAR_OPTIONS", "--blocking-factor=4096")
            .arg("-c")
            .arg(format!(
                "code=0\n{}exit $code",
                back.host_script("find .local .cargo -type f", "the host")
            ))
            .status()
            .unwrap();
        assert!(sent.success());
        assert_eq!(back.finish(), Ok(Returned::Unpacked));
        assert_eq!(
            std::fs::read_to_string(here.join(".local/traces/a.trace")).unwrap(),
            "ride"
        );
        assert!(!here.join(".cargo").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_listener_stops_when_the_host_sent_nothing() {
        let dir = scratch("remote-return-none");
        let back = FileReturn::open(Ipv4Addr::LOCALHOST, &dir).unwrap();
        let address = back.address;
        assert_eq!(back.finish(), Ok(Returned::NothingCame));
        assert!(std::net::TcpStream::connect(address).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_output_outside_local_comes_back_to_the_path_asked_for() {
        let root = Path::new("/work/cycling");
        let mut args: Vec<String> = ["get", "traces/a.trace", "/elsewhere/a \"b\".trace"]
            .map(str::to_owned)
            .into();
        let outputs = output_files(root, "files", &mut args).unwrap();
        assert_eq!(
            outputs,
            [RemoteOutput {
                written: args[2].clone(),
                asked: PathBuf::from("/elsewhere/a \"b\".trace"),
            }]
        );
        let printed = serde_json::json!({"path": args[2]}).to_string();
        assert_eq!(
            outputs[0].show_asked(&printed),
            r#"{"path":"/elsewhere/a \"b\".trace"}"#
        );
        let mut args: Vec<String> = ["/work/cycling/.local/x.png", "--scale", "2"]
            .map(str::to_owned)
            .into();
        assert!(
            output_files(root, "screenshot", &mut args)
                .unwrap()
                .is_empty()
        );
        assert_eq!(args[0], ".local/x.png");
    }

    #[test]
    fn screenshot_events_are_never_return_paths() {
        let root = Path::new("/work/cycling");
        let mut args = vec![
            "--vana=ACT".to_owned(),
            "--vana".into(),
            "NMEA $GNRMC,...".into(),
        ];
        let events = args.clone();
        assert!(
            output_files(root, "screenshot", &mut args)
                .unwrap()
                .is_empty()
        );
        args.push("/elsewhere/frame.png".into());
        let outputs = output_files(root, "screenshot", &mut args).unwrap();
        assert_eq!(args[..3], events);
        assert_eq!(outputs[0].asked, Path::new("/elsewhere/frame.png"));
        assert_eq!(args[3], outputs[0].written);
    }

    #[test]
    fn a_harness_output_directory_can_be_made_on_the_host() {
        let host = scratch("remote-output-dir");
        let mut args: Vec<String> = ["run", "frames", "--output", "/elsewhere/run1"]
            .map(str::to_owned)
            .into();
        let outputs = output_files(Path::new("/work/cycling"), "harness", &mut args).unwrap();
        std::fs::create_dir_all(host.join(".local/remote-output")).unwrap();
        crate::ops::private_dir(&host.join(&outputs[0].written)).unwrap();
        std::fs::remove_dir_all(&host).unwrap();
    }

    #[test]
    fn an_output_never_lands_in_an_existing_directory() {
        let dir = scratch("remote-move");
        std::fs::write(dir.join("returned"), "frame").unwrap();
        std::fs::create_dir(dir.join("asked")).unwrap();
        assert!(move_to(&dir.join("returned"), &dir.join("asked")).is_err());
        assert!(!dir.join("asked/returned").exists());
        let mut args: Vec<String> = ["out.png"].map(str::to_owned).into();
        args[0] = dir.join("asked").display().to_string();
        assert!(output_files(Path::new("/work/cycling"), "screenshot", &mut args).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
