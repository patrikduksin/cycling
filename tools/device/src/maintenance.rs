//! The INFO frame of the bulk-maintenance image's binary protocol: how a
//! flash knows that image booted, since it has no JSON console.

use std::time::{Duration, Instant};

use crate::Result;
use crate::usb::Tty;

const SECTOR: u64 = 512;
const TIMEOUT: Duration = Duration::from_secs(10);

fn crc(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn send(tty: &Tty, data: &[u8], deadline: Instant) -> Result<()> {
    let mut offset = 0;
    while offset < data.len() {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or("USB write timeout")?;
        match tty
            .write(&data[offset..])
            .map_err(|error| error.to_string())?
        {
            Some(written) => offset += written,
            None => {
                let _ = tty.wait(true, left.min(Duration::from_millis(200)));
            }
        }
    }
    Ok(())
}

fn receive(tty: &Tty, length: usize, deadline: Instant) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(length);
    let mut buffer = [0u8; 64];
    while out.len() < length {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or("USB response timeout")?;
        if !tty
            .wait(false, left.min(Duration::from_millis(200)))
            .map_err(|error| error.to_string())?
        {
            continue;
        }
        let want = (length - out.len()).min(buffer.len());
        if let Some(read) = tty
            .read(&mut buffer[..want])
            .map_err(|error| error.to_string())?
        {
            out.extend_from_slice(&buffer[..read]);
        }
    }
    Ok(out)
}

/// Ask the maintenance image for its INFO frame and return the medium size in bytes.
pub fn info(port: &str) -> Result<u64> {
    let tty = Tty::open(port).map_err(|error| format!("{port}: {error}"))?;
    let deadline = Instant::now() + TIMEOUT;
    let sequence = (crate::console::random_u32() & 0x7FFF_FFFE) + 1;
    let mut head = Vec::with_capacity(32);
    head.extend_from_slice(b"C6RQ");
    for word in [1, sequence, 0, 0, 0, crc(&[])] {
        head.extend_from_slice(&u32::to_le_bytes(word));
    }
    head.extend_from_slice(&crc(&head).to_le_bytes());
    send(&tty, &head, deadline)?;
    // Startup text and old frames may remain in the tty: scan for this response only.
    let mut header = receive(&tty, 32, deadline)?;
    let mut discarded = 0;
    while !(&header[..4] == b"C6RP"
        && u32_at(&header, 4) == sequence
        && crc(&header[..28]) == u32_at(&header, 28))
    {
        discarded += 1;
        if discarded > 4096 {
            return Err("initial INFO synchronization exceeded 4096 bytes".into());
        }
        header.remove(0);
        header.extend(receive(&tty, 1, deadline)?);
    }
    let (status, start, count, encoding, checksum) = (
        u32_at(&header, 8),
        u32_at(&header, 12),
        u32_at(&header, 16),
        u32_at(&header, 20),
        u32_at(&header, 24),
    );
    if status != 0 || encoding != 2 || start != 0 || count != 0 {
        return Err(format!(
            "invalid maintenance INFO response (status {status})"
        ));
    }
    let data = receive(&tty, 16, deadline)?;
    if crc(&data) != checksum {
        return Err("maintenance INFO data CRC mismatch".into());
    }
    let total = u64::from_le_bytes(data[..8].try_into().unwrap());
    let sector_size = u32_at(&data, 8);
    let token = u32_at(&data, 12);
    if total == 0 || total > 0xFFFF_FFFF || u64::from(sector_size) != SECTOR || token == 0 {
        return Err("unsupported maintenance INFO geometry or session token".into());
    }
    Ok(total * SECTOR)
}
