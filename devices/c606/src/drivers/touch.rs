//! C606 I2C touch transport. No controller firmware, mode, reset or
//! calibration writes; the `0x38` controller gets register reads only.

use crate::drivers::focaltech;
use crate::drivers::input::Controller;
use crate::drivers::input::Report;
use esp_hal::Async;
use esp_hal::Blocking;
use esp_hal::i2c::master::Error;
use esp_hal::i2c::master::I2c;

const LEGACY: u8 = 0x5a;

/// Stock's sequence: the four `0x38` identity registers, then `0x5a`
/// register `d045` only when `0x38` fails. Neither establishes an exact part.
pub fn probe(bus: &mut I2c<'_, Blocking>) -> Controller {
    crate::drivers::input::select(probe_focaltech(bus), || probe_legacy(bus))
}

fn probe_focaltech(bus: &mut I2c<'_, Blocking>) -> Result<[u8; 4], Error> {
    let mut values = [0; 4];
    for (register, value) in focaltech::PROBE_REGISTERS.iter().zip(&mut values) {
        let mut data = [0; 1];
        bus.write_read(focaltech::ADDRESS, &[*register], &mut data)?;
        *value = data[0];
    }
    Ok(values)
}

fn probe_legacy(bus: &mut I2c<'_, Blocking>) -> Result<[u8; 4], Error> {
    let mut data = [0; 4];
    bus.write_read(LEGACY, &[0xd0, 0x45], &mut data)?;
    Ok(data)
}

pub struct Touch<'d> {
    bus: I2c<'d, Async>,
    controller: Controller,
    /// The last `0x38` report and its raw bytes, so a change of report kind
    /// logs the bytes on both sides of it until the mapping is checked.
    last: Option<(Report, [u8; focaltech::POINT_BYTES])>,
}

impl<'d> Touch<'d> {
    /// Polls wait on the bus interrupt, so other tasks run during a transfer.
    pub fn new(bus: I2c<'d, Blocking>, controller: Controller) -> Self {
        Self {
            bus: bus.into_async(),
            controller,
            last: None,
        }
    }

    pub fn controller(&self) -> Controller {
        self.controller
    }

    pub async fn poll(&mut self) -> Result<Report, Error> {
        match self.controller {
            Controller::FocalTech(_) => self.poll_focaltech().await,
            Controller::Legacy(_) | Controller::None => self.poll_legacy().await,
        }
    }

    /// One read of the status and first point, without the `0x5a` handshake.
    async fn poll_focaltech(&mut self) -> Result<Report, Error> {
        let mut data = [0; focaltech::POINT_BYTES];
        self.bus
            .write_read_async(focaltech::ADDRESS, &[focaltech::POINT_REGISTER], &mut data)
            .await?;
        let report = focaltech::decode(data, focaltech::PANEL);
        let previous = self.last.replace((report, data));
        let changed = previous.is_none_or(|(before, _)| {
            core::mem::discriminant(&before) != core::mem::discriminant(&report)
        });
        if changed {
            log::info!(
                target: "input",
                "touch focaltech report={:?} raw={:02x?} before={:02x?}",
                report,
                data,
                previous.map(|(_, raw)| raw)
            );
        }
        Ok(report)
    }

    async fn poll_legacy(&mut self) -> Result<Report, Error> {
        let mut data = [0; 7];
        self.bus
            .write_read_async(LEGACY, &[0xd0, 0x00], &mut data)
            .await?;
        // End-of-read handshake, also used by stock at 0x4202b898.
        self.bus.write_async(LEGACY, &[0xd0, 0x00, 0xab]).await?;
        Ok(crate::drivers::input::decode(data))
    }
}
