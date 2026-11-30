//! The chip's ROM download mode through espflash: bytes in and out, digests,
//! and the watchdog reset. Every policy (what to read, write or compare)
//! lives in `firmware`.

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

impl Rom {
    /// Enter download mode on `port` with the USB-JTAG reset and load the stub.
    /// Returns the ROM and the chip's MAC, `aa:bb:cc:dd:ee:ff`. Refuses a chip
    /// with secure boot or flash encryption enabled.
    pub fn enter(port: &str, scratch: &Path) -> Result<(Rom, String)> {
        let ids = usb::usb_ids(port).ok_or(format!("{port} is not a USB serial port"))?;
        let serial = serialport::new(port, 115_200)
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
        let mut flasher =
            Flasher::connect(connection, true, true, false, Some(Chip::Esp32s3), None)
                .map_err(esp)?;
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
        let identity =
            usb::normalize_identity(&mac).ok_or("Could not establish device identity")?;
        let identity = identity
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).unwrap())
            .collect::<Vec<_>>()
            .join(":");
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

    /// The stub's MD5 of `range`.
    pub fn digest(&mut self, range: Range) -> Result<u128> {
        self.flasher
            .checksum_md5(range.offset, range.size)
            .map_err(esp)
    }

    /// Whether the flash at `address` holds `bytes`, by the stub's MD5.
    pub fn holds(&mut self, address: u32, bytes: &[u8]) -> Result<bool> {
        let local = u128::from_be_bytes(md5::Md5::digest(bytes).into());
        Ok(self.digest(Range {
            offset: address,
            size: bytes.len() as u32,
        })? == local)
    }

    /// Write and verify. The range is checked against the layout once more,
    /// so a `Write` can never reach past what its variant allows.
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
    /// leaves this device in ROM download mode). Returns up to `seconds` of
    /// what the port printed after it, or None if USB never came back.
    pub fn reboot(
        mut self,
        resolve: &dyn Fn() -> Result<String>,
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

/// Image writes stay inside their slot below the owned ranges; selection
/// writes are one otadata sector. Restore runs come only from the verified backup.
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
