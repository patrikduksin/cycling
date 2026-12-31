use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use espflash::connection::{Connection, ResetAfterOperation, ResetBeforeOperation};
use espflash::flasher::Flasher;
use espflash::target::{Chip, DefaultProgressCallback};
use md5::Digest as _;

use crate::Result;
use crate::layout::{Layout, Range, SECTOR, Write};
use crate::usb;

pub struct Rom {
    flasher: Flasher,
    scratch: PathBuf,
}

fn esp(error: impl std::fmt::Display) -> String {
    format!("espflash: {error}")
}

/// espflash's own seven reset-and-sync attempts give up well inside this;
/// past it the connect is blocked on a chip that never reached the ROM.
const CONNECT_DEADLINE: Duration = Duration::from_secs(60);

/// Run `connect` on its own thread and give up after `deadline`. A connect
/// blocked for good keeps its thread and the port until this process exits.
fn within<T: Send + 'static>(
    deadline: Duration,
    connect: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || sender.send(connect()));
    match receiver.recv_timeout(deadline) {
        Ok(connected) => connected,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "the device did not enter ROM download mode within {} s of a USB reset: a stalled \
             CPU never reaches the ROM, and only a power cycle clears the stall",
            deadline.as_secs()
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("the ROM connect thread panicked".into())
        }
    }
}

impl Rom {
    pub fn enter(port: &usb::Port, scratch: &Path) -> Result<(Rom, String)> {
        let ids = usb::usb_ids(port.path()).ok_or(format!("{port} is not a USB serial port"))?;
        let serial = serialport::new(port.path(), 115_200)
            .timeout(Duration::from_secs(3))
            .open_native()
            .map_err(|error| format!("{port}: {error}"))?;
        let info = serialport::UsbPortInfo {
            vid: ids.vendor,
            pid: ids.product,
            serial_number: ids.serial,
            manufacturer: None,
            product: None,
        };
        // NoResetNoStub: a write leaves the stub running, and only `reboot` resets.
        let connection = Connection::new(
            serial,
            info,
            ResetAfterOperation::NoResetNoStub,
            ResetBeforeOperation::UsbReset,
            115_200,
        );
        let mut flasher = within(CONNECT_DEADLINE, move || {
            Flasher::connect(connection, true, true, false, Some(Chip::Esp32s3), None).map_err(esp)
        })?;
        let identity = match disable_watchdog(&mut flasher).and_then(|()| identify(&mut flasher)) {
            Ok(identity) => identity,
            Err(error) => {
                // Refused in download mode: boot the firmware again rather than leave the ROM up.
                let chip = flasher.chip();
                let reset = chip.rtc_wdt_reset(flasher.connection());
                return Err(match reset {
                    Ok(()) => format!("{error} (the device was reset into its firmware)"),
                    Err(_) => error,
                });
            }
        };
        Ok((
            Rom {
                flasher,
                scratch: scratch.to_owned(),
            },
            identity,
        ))
    }

    /// Exactly `range`'s bytes, vouched for by the stub's MD5.
    pub fn read(&mut self, range: Range) -> Result<Vec<u8>> {
        let path = self.scratch.join(format!("read-{:x}.bin", range.offset));
        self.flasher
            .read_flash(range.offset, range.size, 0x1000, 64, path.clone())
            .map_err(esp)?;
        let data = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let _ = std::fs::remove_file(&path);
        if data.len() != range.size as usize {
            return Err("Short flash read".into());
        }
        Ok(data)
    }

    pub fn digest(&mut self, range: Range) -> Result<u128> {
        self.flasher
            .checksum_md5(range.offset, range.size)
            .map_err(esp)
    }

    pub fn holds(&mut self, address: u32, bytes: &[u8]) -> Result<bool> {
        let local = u128::from_be_bytes(md5::Md5::digest(bytes).into());
        Ok(self.digest(Range {
            offset: address,
            size: bytes.len() as u32,
        })? == local)
    }

    pub fn write(&mut self, write: &Write, layout: &Layout) -> Result<()> {
        let address = write.address(layout);
        let bytes = write.bytes();
        let range = Range {
            offset: address,
            size: bytes.len() as u32,
        };
        allowed(write, range, layout)?;
        self.flasher
            .write_bin_to_flash(address, bytes, &mut DefaultProgressCallback)
            .map_err(esp)?;
        if !self.holds(address, bytes)? {
            return Err(format!("Device digest mismatch after writing {address:#x}"));
        }
        Ok(())
    }

    /// The RTC watchdog reset, which boots the selected app (an RTS reset
    /// leaves this device in ROM download mode).
    pub fn reboot(
        mut self,
        resolve: &dyn Fn() -> Result<usb::Port>,
        seconds: Duration,
    ) -> Option<Vec<u8>> {
        let chip = self.flasher.chip();
        // The reset can cut the last register write's reply; the capture judges the boot.
        if let Err(error) = chip.rtc_wdt_reset(self.flasher.connection()) {
            eprintln!("watchdog reset: {error}");
        }
        drop(self);
        let deadline = Instant::now() + seconds;
        let mut captured = Vec::new();
        let mut attached = false;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok(port) = resolve() else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            if usb::capture(&port, left, |data| captured.extend_from_slice(data)).is_ok() {
                attached = true;
            } else {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        attached.then_some(captured)
    }
}

/// The USB reset keeps the RTC domain, so the firmware's run watchdog still
/// counts in the ROM (seen enabled there on the C606) and would cut a long
/// read. espflash's stub happens to turn it off on load; this does not lean on it.
fn disable_watchdog(flasher: &mut Flasher) -> Result<()> {
    const WRITE_KEY: u32 = 0x50D8_3AA1;
    let chip = flasher.chip();
    let (Some(protect), Some(config0)) = (chip.wdt_wprotect(), chip.wdt_config0()) else {
        return Err(format!("espflash names no RTC watchdog for {chip}"));
    };
    let connection = flasher.connection();
    for (address, value) in [(protect, WRITE_KEY), (config0, 0), (protect, 0)] {
        connection.write_reg(address, value, None).map_err(esp)?;
    }
    Ok(())
}

/// The chip's MAC as `aa:bb:cc:dd:ee:ff`, once it is known to accept unsigned images.
fn identify(flasher: &mut Flasher) -> Result<String> {
    if flasher.secure_download_mode() {
        return Err("The chip is in secure download mode; this procedure needs it off".into());
    }
    let security = flasher.security_info().map_err(esp)?;
    let secure_boot = security.flags & 1 != 0;
    let encrypted = security.flash_crypt_cnt.count_ones() % 2 == 1;
    if secure_boot || encrypted {
        return Err("This procedure requires secure boot and flash encryption disabled".into());
    }
    let chip = flasher.chip();
    let mac = chip.mac_address(flasher.connection()).map_err(esp)?;
    let identity = usb::normalize_identity(&mac).ok_or("Could not establish device identity")?;
    Ok(identity
        .as_bytes()
        .chunks(2)
        .map(|pair| std::str::from_utf8(pair).unwrap())
        .collect::<Vec<_>>()
        .join(":"))
}

pub(crate) fn allowed(write: &Write, range: Range, layout: &Layout) -> Result<()> {
    let ok = match write {
        Write::Image { slot, .. } => {
            let slot = layout.slot(slot.slot());
            range.offset == slot.offset && range.size <= layout.image_cap
        }
        Write::Selection(_) => {
            let otadata = layout.metadata.end() - 2 * SECTOR;
            range.size == SECTOR && (range.offset == otadata || range.offset == otadata + SECTOR)
        }
        Write::Restore(_) => range.end() <= layout.flash_size,
    };
    let owned = layout
        .owned
        .iter()
        .find(|(_, owned)| owned.offset < range.end() && range.offset < owned.end());
    match (ok, owned, write) {
        (false, _, _) => Err(format!(
            "Refusing a write of {:#x} bytes at {:#x}",
            range.size, range.offset
        )),
        (true, Some((region, _)), Write::Image { .. } | Write::Selection(_)) => Err(format!(
            "Refusing a write at {:#x}: it reaches the owned {region} range",
            range.offset
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::within;
    use std::time::{Duration, Instant};

    #[test]
    fn a_connect_that_never_returns_fails_at_its_deadline_naming_a_power_cycle() {
        let began = Instant::now();
        let error = within(Duration::from_millis(50), || -> crate::Result<()> {
            std::thread::sleep(Duration::from_secs(5));
            Ok(())
        })
        .unwrap_err();
        assert!(began.elapsed() < Duration::from_secs(2));
        assert!(error.contains("ROM download mode within 0 s"), "{error}");
        assert!(error.contains("power cycle"), "{error}");
    }

    #[test]
    fn a_connect_that_answers_returns_its_result() {
        assert_eq!(within(Duration::from_secs(5), || Ok(7)), Ok(7));
        assert_eq!(
            within(Duration::from_secs(5), || -> crate::Result<()> {
                Err("refused".into())
            }),
            Err("refused".into())
        );
    }
}
