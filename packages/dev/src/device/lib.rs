mod against;
mod backtrace;
mod ble;
mod console;
mod firmware;
mod fitted;
mod harness;
mod layout;
mod logs;
mod nightly;
mod ops;
mod remote;
mod rides;
mod rom;
mod scenario;
mod terminal;
mod transfer;
mod tree;
mod twin;
mod upgrade;
mod usb;
mod volumes;
mod workout;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

type Result<T> = std::result::Result<T, String>;

pub struct Paths {
    pub root: PathBuf,
    pub device_local: PathBuf,
}

impl Paths {
    pub fn of(root: &Path) -> Paths {
        let common = Command::new("git")
            .current_dir(root)
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()));
        let primary = common.as_deref().and_then(Path::parent).unwrap_or(root);
        Paths {
            root: root.to_owned(),
            device_local: primary.join(".local"),
        }
    }

    fn evidence(&self, kind: &str) -> Result<(PathBuf, String)> {
        use std::os::unix::fs::DirBuilderExt;
        let relative = format!(".local/{kind}/{}", nanos());
        let path = self.root.join(&relative);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok((path, relative))
    }
}

pub fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

/// `cargo` for a nested call, without the variables `cargo run` set for this
/// binary (sccache keys a compile on every `CARGO_*` variable).
pub fn cargo(root: &Path) -> Command {
    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command.current_dir(root);
    for (name, _) in std::env::vars() {
        if name.starts_with("CARGO_PKG_")
            || matches!(
                name.as_str(),
                "CARGO_MANIFEST_DIR"
                    | "CARGO_MANIFEST_PATH"
                    | "CARGO_CRATE_NAME"
                    | "CARGO_BIN_NAME"
                    | "CARGO_PRIMARY_PACKAGE"
            )
        {
            command.env_remove(name);
        }
    }
    command
}

pub const USAGE: &str = "\
device ops (cargo dev <op> [--port TTY] [--device NAME]):
  backup             one-time full-flash backup into the primary checkout's .local/device;
                     with a backup there, verify it against the device instead
  flash              build the firmware, write the slot not running, check every owned
                     range is unchanged, boot it and return once it admits work;
                     --release flashes the release image riders ride, not the dev build
  flash-image        flash .local/cycling.bin (or --image PATH) without building
  rollback           boot the validated cycling image in the other slot
  stock              restore the complete verified backup (--confirm-restore skips the prompt);
                     stock then formats the whole MMC: rides, traces and terrain are lost
  stock-select       boot stock in slot A while it still holds the verified stock image;
                     stock then formats the whole MMC
  terminal [CMD]     one command, or an interactive session; RESTART returns once ready
                     (--timeout SECONDS for the reply, default 8)
  logs               --seconds N, --until REGEX, --command CMD (sent once): JSON records
                     into .local/logs/<ns>
  monitor            raw USB output without a reset (--seconds N, default 15)
  time-sync          set the device clock from this machine's
  format             what each store holds; --confirm erases rides, settings and files
  backtrace [LOG]    decode code addresses (stdin when no log) against the image's ELF
  device-port        the backed-up C606's tty, without opening it
  device <op> ...    run <op> on CYCLING_DEVICE_HOST (device ops go there by themselves
                     while it is set)";

pub fn usage() -> String {
    format!("{USAGE}\n{}\n{}\n{}", tree::USAGE, ops::USAGE, ble::USAGE)
}

struct Args {
    words: Vec<String>,
}

impl Args {
    fn take_value(&mut self, name: &str) -> Result<Option<String>> {
        let flag = format!("--{name}");
        let prefix = format!("--{name}=");
        if let Some(at) = self
            .words
            .iter()
            .position(|word| *word == flag || word.starts_with(&prefix))
        {
            if self.words[at] != flag {
                return Ok(Some(self.words.remove(at)[prefix.len()..].to_owned()));
            }
            if at + 1 >= self.words.len() {
                return Err(format!("{flag} needs a value"));
            }
            let value = self.words.remove(at + 1);
            self.words.remove(at);
            return Ok(Some(value));
        }
        Ok(None)
    }

    fn take_values(&mut self, name: &str) -> Result<Vec<String>> {
        let mut values = Vec::new();
        while let Some(value) = self.take_value(name)? {
            values.push(value);
        }
        Ok(values)
    }

    fn take_flag(&mut self, name: &str) -> bool {
        let flag = format!("--{name}");
        let before = self.words.len();
        self.words.retain(|word| *word != flag);
        self.words.len() != before
    }

    fn seconds(&mut self, name: &str) -> Result<Option<Duration>> {
        self.take_value(name)?
            .map(|value| {
                value
                    .parse::<f64>()
                    .ok()
                    .filter(|seconds| *seconds > 0.0 && seconds.is_finite())
                    .map(Duration::from_secs_f64)
                    .ok_or(format!("--{name} must be a positive number of seconds"))
            })
            .transpose()
    }

    fn rest(self) -> Result<Vec<String>> {
        if let Some(flag) = self.words.iter().find(|word| word.starts_with("--")) {
            return Err(format!("unknown option {flag}"));
        }
        Ok(self.words)
    }

    fn done(self) -> Result<()> {
        match self.rest()?.first() {
            Some(word) => Err(format!("unexpected argument {word}")),
            None => Ok(()),
        }
    }
}

const DEVICE_OPS: &[&str] = &[
    "backup",
    "flash",
    "flash-image",
    "rollback",
    "stock",
    "stock-select",
    "terminal",
    "logs",
    "monitor",
    "time-sync",
    "format",
    "ble-http",
    "ble-security",
    "ble-sensor",
];

/// Run `op` if it is a device op; None leaves it to the caller.
pub fn run(root: &Path, op: &str, args: &[String]) -> Option<ExitCode> {
    let device_op = DEVICE_OPS.contains(&op) || ops::OPS.contains(&op);
    if op == "trace" && args.first().is_some_and(|word| word == "pull") {
        let paths = Paths::of(root);
        let mut words = Args {
            words: args.to_vec(),
        };
        let pulled = words
            .take_value("port")
            .and_then(|port| ops::trace_pull(&paths, words, port));
        return Some(pulled.unwrap_or_else(|error| {
            eprintln!("cargo dev trace pull: {error}");
            ExitCode::FAILURE
        }));
    }
    let against = args
        .iter()
        .any(|a| a == "--against" || a.starts_with("--against="));
    let host_op: Option<fn(&Path, Args) -> Result<ExitCode>> =
        match (op, args.first().map(String::as_str)) {
            ("trace", Some("upgrade")) => Some(upgrade::run),
            ("trace", Some("nightly")) => Some(nightly::run),
            ("replay", _) if against => Some(against::run),
            _ => None,
        };
    if let Some(host_op) = host_op {
        let words = match op {
            "trace" => args[1..].to_vec(),
            _ => args.to_vec(),
        };
        return Some(host_op(root, Args { words }).unwrap_or_else(|error| {
            eprintln!("cargo dev {op}: {error}");
            ExitCode::from(2)
        }));
    }
    if !device_op && !matches!(op, "backtrace" | "device-port" | "device") {
        return None;
    }
    let paths = Paths::of(root);
    let result = if op == "device" {
        match args.split_first() {
            Some((task, rest)) => remote::run(&paths, task, rest),
            None => Err(format!("usage: cargo dev device <op> [args...]\n\n{USAGE}")),
        }
    } else if (device_op || op == "device-port")
        && remote::host().is_some()
        && !names_a_port(args)
        && !host_only(op, args)
    {
        match (op == "files")
            .then(|| tree::fit_through_host(root, args))
            .flatten()
        {
            Some((export, fit)) => remote::run(&paths, op, &export).and_then(|code| {
                if code == ExitCode::SUCCESS {
                    local(&paths, op, &fit)
                } else {
                    Ok(code)
                }
            }),
            None => remote::run(&paths, op, args),
        }
    } else {
        local(&paths, op, args)
    };
    Some(result.unwrap_or_else(|error| {
        eprintln!("cargo dev {op}: {error}");
        ExitCode::FAILURE
    }))
}

/// An op that reads no device even while one is elsewhere.
fn host_only(op: &str, args: &[String]) -> bool {
    let from = args
        .iter()
        .any(|arg| arg == "--from" || arg.starts_with("--from="));
    (op == "workout-load" && args.iter().any(|arg| arg == "--dry-run")) || (op == "files" && from)
}

fn names_a_port(args: &[String]) -> bool {
    std::env::var("CYCLING_PORT").is_ok_and(|port| !port.is_empty())
        || args
            .iter()
            .any(|arg| arg == "--port" || arg.starts_with("--port="))
}

fn local(paths: &Paths, op: &str, args: &[String]) -> Result<ExitCode> {
    let mut args = Args {
        words: args.to_vec(),
    };
    let device = args.take_value("device")?.or_else(|| {
        std::env::var("CYCLING_DEVICE")
            .ok()
            .filter(|name| !name.is_empty())
    });
    let port = args.take_value("port")?;
    if ops::OPS.contains(&op) {
        return ops::run(paths, op, args, port, device.as_deref());
    }
    match op {
        "ble-http" | "ble-security" | "ble-sensor" => {
            return ble::run(paths, op, args, port.as_deref());
        }
        "backtrace" => {
            let elf = args.take_value("elf")?.map(PathBuf::from);
            let logs: Vec<PathBuf> = args.rest()?.into_iter().map(PathBuf::from).collect();
            backtrace::run(paths, &logs, elf)?;
            return Ok(ExitCode::SUCCESS);
        }
        "device-port" => {
            args.done()?;
            println!("{}", usb::select_port(None, paths)?);
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    let firmware = |action| -> Result<ExitCode> {
        if std::env::var_os("CYCLING_FLASHER").is_some() {
            return Err("behind the browser bridge, run backup, flash, flash-image, rollback, stock and stock-select as `cycling <op>`".into());
        }
        let layout = layout::Layout::selected(&paths.root, device.as_deref())?;
        let lock = usb::DeviceLock::acquire(paths)?;
        let resolve = || lock.port(port.as_deref(), paths);
        firmware::run(paths, &layout, &resolve, action)?;
        Ok(ExitCode::SUCCESS)
    };
    match op {
        "flash" => {
            let release = args.take_flag("release");
            args.done()?;
            let mut build = cargo(&paths.root);
            build.args(["dev", "build"]);
            if release {
                build.arg("--release");
            }
            let built = build
                .status()
                .map_err(|error| format!("cargo dev build: {error}"))?;
            if !built.success() {
                return Err("the firmware build failed".into());
            }
            firmware(firmware::Action::Flash(
                paths.root.join(".local/cycling.bin"),
            ))
        }
        "flash-image" => {
            let image = args
                .take_value("image")?
                .map_or(paths.root.join(".local/cycling.bin"), PathBuf::from);
            args.done()?;
            firmware(firmware::Action::Flash(image))
        }
        "backup" => {
            args.done()?;
            firmware(firmware::Action::Backup)
        }
        "rollback" => {
            args.done()?;
            firmware(firmware::Action::Rollback)
        }
        "stock" => {
            let confirmed = args.take_flag("confirm-restore");
            args.done()?;
            firmware(firmware::Action::Stock { confirmed })
        }
        "stock-select" => {
            args.done()?;
            firmware(firmware::Action::StockSelect)
        }
        "terminal" => {
            let timeout = args.seconds("timeout")?.unwrap_or(console::REPLY_SECONDS);
            let words = args.rest()?;
            let command = (!words.is_empty()).then(|| words.join(" "));
            let (directory, _) = paths.evidence("terminal")?;
            let lock = usb::DeviceLock::acquire(paths)?;
            let resolve = || lock.port(port.as_deref(), paths);
            let exchange = terminal::Exchange {
                resolve: &resolve,
                log: &directory.join("usb.log"),
                timeout,
            };
            Ok(if exchange.run(command)? {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        "logs" => {
            let seconds = args
                .seconds("seconds")?
                .ok_or("logs needs --seconds N: a capture always ends by itself")?;
            let until = args
                .take_value("until")?
                .map(|pattern| {
                    regex::Regex::new(&pattern).map_err(|error| format!("--until: {error}"))
                })
                .transpose()?;
            let commands = args.take_values("command")?;
            args.done()?;
            for command in &commands {
                console::check_command(command, 99)?;
            }
            let (directory, relative) = paths.evidence("logs")?;
            let lock = usb::DeviceLock::acquire(paths)?;
            let resolve = || lock.port(port.as_deref(), paths);
            let port = resolve()?;
            let until_given = until.is_some();
            let matched = logs::collect(logs::Capture {
                port: &port,
                directory: &directory,
                seconds,
                commands: &commands,
                until,
            })?;
            println!("{relative}");
            match matched {
                Some(line) => {
                    eprintln!("matched: {line}");
                    Ok(ExitCode::SUCCESS)
                }
                None if until_given => {
                    eprintln!("--until matched nothing in {} s", seconds.as_secs_f64());
                    Ok(ExitCode::FAILURE)
                }
                None => Ok(ExitCode::SUCCESS),
            }
        }
        "monitor" => {
            let seconds = args.seconds("seconds")?.unwrap_or(Duration::from_secs(15));
            args.done()?;
            let lock = usb::DeviceLock::acquire(paths)?;
            let resolve = || lock.port(port.as_deref(), paths);
            let port = resolve()?;
            let mut out = std::io::stdout();
            usb::capture(&port, seconds, |data| {
                let _ = std::io::Write::write_all(&mut out, data);
                let _ = std::io::Write::flush(&mut out);
            })
            .map_err(|error| format!("{port}: {error}"))?;
            Ok(ExitCode::SUCCESS)
        }
        "time-sync" => {
            args.done()?;
            let (directory, _) = paths.evidence("terminal")?;
            let lock = usb::DeviceLock::acquire(paths)?;
            let resolve = || lock.port(port.as_deref(), paths);
            terminal::time_sync(&resolve()?, &directory.join("usb.log"))?;
            Ok(ExitCode::SUCCESS)
        }
        "format" => {
            let confirm = args.take_flag("confirm");
            args.done()?;
            let (directory, _) = paths.evidence("volumes")?;
            let lock = usb::DeviceLock::acquire(paths)?;
            let resolve = || lock.port(port.as_deref(), paths);
            terminal::format(&resolve, &directory.join("usb.log"), confirm)?;
            Ok(ExitCode::SUCCESS)
        }
        _ => unreachable!("{op} is listed in DEVICE_OPS"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ble_sensor_is_a_remote_routed_device_op() {
        assert!(super::DEVICE_OPS.contains(&"ble-sensor"));
        assert!(!super::host_only("ble-sensor", &["hr".into()]));
    }

    #[test]
    fn an_export_read_stays_here_in_either_spelling() {
        use super::host_only;
        let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_owned).collect() };
        assert!(host_only("files", &words("get rides/ --from e")));
        assert!(host_only("files", &words("get rides/ride-1.fit --from=e")));
        assert!(!host_only("files", &words("get rides/ride-1.fit")));
    }

    /// eFuses are one-time programmable: nothing in this crate may call
    /// espflash's eFuse writer.
    #[test]
    fn no_source_writes_an_efuse() {
        let writer = ["write", "_efuse"].concat();
        let sources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![sources];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let text = std::fs::read_to_string(&path).unwrap();
                    assert!(!text.contains(&writer), "{} names {writer}", path.display());
                }
            }
        }
    }
}
