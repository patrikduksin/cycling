//! The one device lock, port selection, and the no-reset tty every console
//! tool shares.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::{Paths, Result};

/// Exclusive use of the device, shared by every checkout of the repository
/// (the lock lives in the primary checkout's `.local`) and by the Python tools,
/// which take the same `flock`.
pub struct DeviceLock {
    _file: File,
}

/// How long a task waits for another task's hold on the device before it
/// fails. `CYCLING_LOCK_WAIT=0` fails at once.
const LOCK_WAIT: Duration = Duration::from_secs(180);

impl DeviceLock {
    pub fn acquire(paths: &Paths) -> Result<DeviceLock> {
        let wait = std::env::var("CYCLING_LOCK_WAIT")
            .ok()
            .and_then(|value| value.parse().ok())
            .map_or(LOCK_WAIT, Duration::from_secs);
        std::fs::create_dir_all(&paths.device_local)
            .map_err(|error| format!("{}: {error}", paths.device_local.display()))?;
        let path = paths.device_local.join("usb.lock");
        let file = File::options()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let started = Instant::now();
        let mut reported = None;
        loop {
            match file.try_lock() {
                Ok(()) => {
                    if reported.is_some() {
                        eprintln!(
                            "device lock: taken after {:.0} s",
                            started.elapsed().as_secs_f64()
                        );
                    }
                    return Ok(DeviceLock { _file: file });
                }
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(format!("{}: {error}", path.display()));
                }
            }
            let holder = holder(&path).unwrap_or_else(|| "a process this host cannot name".into());
            if started.elapsed() >= wait {
                return Err(format!(
                    "Another device task holds the USB lock ({holder}); gave up after {} s",
                    wait.as_secs()
                ));
            }
            if reported.as_ref() != Some(&holder) {
                eprintln!(
                    "device lock: held by {holder}; waiting up to {} s",
                    wait.as_secs()
                );
                reported = Some(holder);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// The process holding the lock file's flock, from /proc/locks.
fn holder(path: &Path) -> Option<String> {
    // Match the inode alone: btrfs reports another device number in stat than in /proc/locks.
    let inode = std::fs::metadata(path).ok()?.ino().to_string();
    let locks = std::fs::read_to_string("/proc/locks").ok()?;
    let pid = locks.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        (fields.get(1) == Some(&"FLOCK")
            && fields.get(5).and_then(|id| id.rsplit(':').next()) == Some(inode.as_str()))
        .then(|| fields[4].to_owned())
    })?;
    let command = std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|raw| {
            raw.split(|&byte| byte == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let command: String = command.chars().take(160).collect();
    Some(format!("pid {pid}: {command}"))
}

/// The tty to use: `--port`, then `CYCLING_PORT`, then the one connected C606
/// whose USB serial is the backup's identity. Discovery reads sysfs only.
pub fn select_port(explicit: Option<&str>, paths: &Paths) -> Result<String> {
    if let Some(port) = explicit.filter(|port| !port.is_empty()) {
        return Ok(port.to_owned());
    }
    if let Ok(port) = std::env::var("CYCLING_PORT")
        && !port.is_empty()
    {
        return Ok(port);
    }
    discover(
        Path::new("/sys/class/tty"),
        &paths.device_local.join("device/manifest.json"),
    )
    .map(|port| port.display().to_string())
    .map_err(|error| {
        format!("device port discovery failed: {error}; pass --port or set CYCLING_PORT")
    })
}

pub fn normalize_identity(value: &str) -> Option<String> {
    let normalized: String = value
        .trim()
        .to_lowercase()
        .chars()
        .filter(|&c| c != ':' && c != '-')
        .collect();
    (normalized.len() == 12 && normalized.chars().all(|c| c.is_ascii_hexdigit()))
        .then_some(normalized)
}

/// Messages carry no identity or manifest contents.
pub fn discover(sysfs: &Path, manifest: &Path) -> std::result::Result<PathBuf, &'static str> {
    let text = std::fs::read_to_string(manifest)
        .map_err(|_| "private backup manifest is unavailable or invalid")?;
    let identity = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value["identity"].as_str().and_then(normalize_identity))
        .ok_or("private backup manifest is unavailable or invalid")?;
    let entries = std::fs::read_dir(sysfs).map_err(|_| "tty sysfs metadata is unavailable")?;
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(number) = name.strip_prefix("ttyACM") else {
            continue;
        };
        if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Some(usb) = entry
            .path()
            .canonicalize()
            .ok()
            .and_then(|tty| usb_device(&tty))
        else {
            continue;
        };
        // Stop at the first USB device, never attribute a child to its hub.
        if usb.vendor == 0x303a
            && usb.product == 0x1001
            && usb
                .serial
                .as_deref()
                .and_then(normalize_identity)
                .as_deref()
                == Some(&identity)
        {
            matches.push(PathBuf::from("/dev").join(&name));
        }
    }
    match matches.as_slice() {
        [one] => Ok(one.clone()),
        _ => Err("expected exactly one C606 matching the private backup manifest"),
    }
}

pub struct UsbIds {
    pub vendor: u16,
    pub product: u16,
    pub serial: Option<String>,
}

/// The nearest USB device above a sysfs tty node.
fn usb_device(tty: &Path) -> Option<UsbIds> {
    let read = |dir: &Path, name: &str| std::fs::read_to_string(dir.join(name)).ok();
    tty.ancestors().find_map(|dir| {
        let vendor = read(dir, "idVendor")?;
        let product = read(dir, "idProduct")?;
        Some(UsbIds {
            vendor: u16::from_str_radix(vendor.trim(), 16).ok()?,
            product: u16::from_str_radix(product.trim(), 16).ok()?,
            serial: read(dir, "serial").map(|serial| serial.trim().to_owned()),
        })
    })
}

/// The USB ids of a /dev tty, as espflash needs them.
pub fn usb_ids(port: &str) -> Option<UsbIds> {
    let name = Path::new(port).canonicalize().ok()?;
    let node = Path::new("/sys/class/tty").join(name.file_name()?);
    usb_device(&node.canonicalize().ok()?)
}

/// A Linux tty opened raw at 115200 without modem-control changes, reset or
/// input flushing: opening it never resets the device.
pub struct Tty {
    fd: OwnedFd,
}

impl Tty {
    pub fn open(port: &str) -> io::Result<Tty> {
        let path = std::ffi::CString::new(port).map_err(|_| ErrorKind::InvalidInput)?;
        // SAFETY: path is a valid C string; the descriptor is owned below.
        let raw = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: raw is a fresh descriptor nobody else owns.
        let tty = Tty {
            fd: unsafe { OwnedFd::from_raw_fd(raw) },
        };
        // SAFETY: termios is plain data, filled by tcgetattr before use.
        let mut attrs: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: the fd is open and attrs is a valid termios.
        unsafe {
            if libc::tcgetattr(raw, &mut attrs) != 0 {
                return Err(io::Error::last_os_error());
            }
            libc::cfmakeraw(&mut attrs);
            attrs.c_cflag = (attrs.c_cflag | libc::CLOCAL | libc::CREAD) & !libc::HUPCL;
            libc::cfsetispeed(&mut attrs, libc::B115200);
            libc::cfsetospeed(&mut attrs, libc::B115200);
            if libc::tcsetattr(raw, libc::TCSANOW, &attrs) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(tty)
    }

    /// Release DTR and RTS, as a boot capture after a reset needs.
    pub fn release_lines(&self) -> io::Result<()> {
        let lines: libc::c_int = libc::TIOCM_DTR | libc::TIOCM_RTS;
        // SAFETY: TIOCMBIC takes a pointer to an int bit mask.
        if unsafe { libc::ioctl(self.fd.as_raw_fd(), libc::TIOCMBIC, &lines) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Wait until readable (or writable) or the timeout passes.
    pub fn wait(&self, writable: bool, timeout: Duration) -> io::Result<bool> {
        let mut poll = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: if writable {
                libc::POLLOUT
            } else {
                libc::POLLIN
            },
            revents: 0,
        };
        let millis = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, millis) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(error)
            };
        }
        if ready > 0 && poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::new(ErrorKind::BrokenPipe, "USB disconnected"));
        }
        Ok(ready > 0)
    }

    /// Bytes available now; `Ok(None)` when none are, an error once the device is gone.
    pub fn read(&self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        // SAFETY: buffer is valid for its length.
        let read = unsafe {
            libc::read(
                self.fd.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        match read {
            0 => Err(io::Error::new(ErrorKind::BrokenPipe, "USB disconnected")),
            n if n > 0 => Ok(Some(n as usize)),
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() == ErrorKind::WouldBlock {
                    Ok(None)
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Bytes accepted now; `Ok(None)` when the tty takes none yet.
    pub fn write(&self, data: &[u8]) -> io::Result<Option<usize>> {
        // SAFETY: data is valid for its length.
        let written = unsafe { libc::write(self.fd.as_raw_fd(), data.as_ptr().cast(), data.len()) };
        if written >= 0 {
            return Ok(Some(written as usize));
        }
        let error = io::Error::last_os_error();
        if error.kind() == ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(error)
        }
    }
}

/// Raw bytes for up to `seconds` with DTR and RTS released: what a reset
/// prints. Whatever arrived before the port went away still counts.
pub fn capture(port: &str, seconds: Duration, mut out: impl FnMut(&[u8])) -> io::Result<()> {
    let tty = Tty::open(port)?;
    // A bridged pty has no modem lines; a real tty must not hold the chip in reset.
    let _ = tty.release_lines();
    let deadline = Instant::now() + seconds;
    let mut buffer = [0u8; 4096];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match tty.wait(false, left.min(Duration::from_millis(200))) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return Ok(()),
        }
        match tty.read(&mut buffer) {
            Ok(Some(read)) => out(&buffer[..read]),
            Ok(None) => {}
            Err(_) => return Ok(()),
        }
    }
    Ok(())
}
