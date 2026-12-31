//! The low-level host sequence is adapted from the Apache-2.0 OR MIT licensed
//! `esp-hal` 1.2.1 SDMMC driver. The project remains pinned to HAL 1.1.2, so
//! this module uses the already-matched ESP32-S3 PAC directly while retaining
//! ownership of the HAL peripheral and recovered GPIO tokens.
//!
//! Every wait here busy-polls on the calling task and blocks the executor:
//! up to COMMAND_TIMEOUT per command phase, BUSY_TIMEOUT for programming and
//! CMD13 readiness, INIT_TIMEOUT for card identification and 20 ms after CMD0.
//! The `device_api::bulk` contract is synchronous, so these waits cannot yield
//! without making that contract and its console and VANA callers async. Keep
//! command sequencing and DMA buffer lifetimes unchanged if that happens.

use core::sync::atomic::AtomicU32;
use core::sync::atomic::Ordering;
use core::sync::atomic::compiler_fence;

use crate::drivers::sdmmc_probe::ProtocolError;
use crate::drivers::sdmmc_probe::check_app_command;
use crate::drivers::sdmmc_probe::check_r1;
use crate::drivers::sdmmc_probe::check_r6;
use crate::drivers::sdmmc_probe::sd_sector_count;

use esp_hal::gpio::DriveMode;
use esp_hal::gpio::Flex;
use esp_hal::gpio::InputConfig;
use esp_hal::gpio::InputSignal;
use esp_hal::gpio::OutputConfig;
use esp_hal::gpio::OutputSignal;
use esp_hal::gpio::Pin;
use esp_hal::gpio::Pull;
use esp_hal::peripherals::SDHOST;
use esp_hal::time::Duration;
use esp_hal::time::Instant;
use static_cell::ConstStaticCell;

const SLOT: u8 = 1;
pub const RUN: usize = 8;

/// EXT_CSD byte offsets (JESD84-B51 section 7.4).
const EXT_CSD_BUS_WIDTH: u8 = 183;
const EXT_CSD_HS_TIMING: u8 = 185;
const EXT_CSD_POWER_CLASS: u8 = 187;
const EXT_CSD_CARD_TYPE: usize = 196;
const EXT_CSD_PWR_CL_52_360: usize = 202;
const EXT_CSD_PWR_CL_26_360: usize = 203;
/// Identity fields `widen` reads before and after its switches: EXT_CSD_REV,
/// CSD_STRUCTURE, SEC_COUNT (four bytes) and SEC_FEATURE_SUPPORT.
const EXT_CSD_REV: usize = 192;
const EXT_CSD_CSD_STRUCTURE: usize = 194;
const EXT_CSD_SEC_COUNT: usize = 212;
const EXT_CSD_SEC_FEATURE_SUPPORT: usize = 231;
/// CARD_TYPE bit: high-speed SDR up to 52 MHz.
const CARD_TYPE_HS_52: u8 = 1 << 1;
const BUS_WIDTH_4_SDR: u8 = 1;
/// CMD6 SWITCH: access mode WRITE_BYTE, normal command set.
const SWITCH_WRITE_BYTE: u32 = 3 << 24;
const SWITCH_COMMAND_SET_NORMAL: u32 = 1;
const COMMAND_TIMEOUT: Duration = Duration::from_millis(150);
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);
const INIT_TIMEOUT: Duration = Duration::from_millis(1_200);

const EVT_RESP_ERR: u32 = 1 << 1;
const EVT_CMD_DONE: u32 = 1 << 2;
const EVT_DATA_OVER: u32 = 1 << 3;
const EVT_RCRC: u32 = 1 << 6;
const EVT_DCRC: u32 = 1 << 7;
const EVT_RTO: u32 = 1 << 8;
const EVT_DTO: u32 = 1 << 9;
const EVT_HTO: u32 = 1 << 10;
const EVT_FRUN: u32 = 1 << 11;
const EVT_HLE: u32 = 1 << 12;
const EVT_SBE: u32 = 1 << 13;
const EVT_EBE: u32 = 1 << 15;
const CTRL_DMA_ENABLE: u32 = 1 << 5;
const CTRL_USE_INTERNAL_DMA: u32 = 1 << 25;
const DESC_LAST: u32 = 1 << 2;
const DESC_FIRST: u32 = 1 << 3;
const DESC_CHAINED: u32 = 1 << 4;
const DESC_OWN: u32 = 1 << 31;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sd,
    Mmc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Timeout,
    ResponseTimeout,
    ResponseCrc,
    Response,
    HardwareLocked,
    DataTimeout,
    DataCrc,
    Fifo,
    StartBit,
    Dma,
    Protocol(ProtocolError),
    InterfaceCondition,
    InitializationTimeout,
    Readback,
}

impl From<ProtocolError> for Error {
    fn from(value: ProtocolError) -> Self {
        Self::Protocol(value)
    }
}

impl Error {
    fn name(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::ResponseTimeout => "response_timeout",
            Self::ResponseCrc => "response_crc",
            Self::Response => "response",
            Self::HardwareLocked => "hardware_locked",
            Self::DataTimeout => "data_timeout",
            Self::DataCrc => "data_crc",
            Self::Fifo => "fifo",
            Self::StartBit => "start_bit",
            Self::Dma => "dma",
            Self::Protocol(ProtocolError::AppCommand) => "protocol_app_command",
            Self::Protocol(ProtocolError::Capacity) => "protocol_capacity",
            Self::Protocol(ProtocolError::CardStatus) => "protocol_card_status",
            Self::Protocol(ProtocolError::UnsupportedCsd) => "protocol_unsupported_csd",
            Self::InterfaceCondition => "interface_condition",
            Self::InitializationTimeout => "initialization_timeout",
            Self::Readback => "readback",
        }
    }
}

/// Where a media failure happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Open = 1,
    Clock = 2,
    Read = 3,
    Transfer = 4,
    Recover = 5,
}

const STAGES: [&str; 6] = ["none", "open", "clock", "read", "transfer", "recover"];
const ERRORS: [&str; 18] = [
    "unknown",
    "timeout",
    "response_timeout",
    "response_crc",
    "response",
    "hardware_locked",
    "data_timeout",
    "data_crc",
    "fifo",
    "start_bit",
    "dma",
    "protocol_app_command",
    "protocol_capacity",
    "protocol_card_status",
    "protocol_unsupported_csd",
    "interface_condition",
    "initialization_timeout",
    "readback",
];

/// Media failures kept for STATUS. The boot log ring is too small to keep the
/// line naming the first failure, and a failed medium stays failed until it
/// recovers, so the root cause must outlive the log. The slowest owned write
/// since the trace last took it: one whole call, a run of up to [`RUN`]
/// sectors with its read-back, not one sector.
pub struct Health {
    first: AtomicU32,
    last: AtomicU32,
    recoveries: AtomicU32,
    recover_failures: AtomicU32,
    recover_max_ms: AtomicU32,
    write_max_us: AtomicU32,
}

pub static HEALTH: Health = Health {
    first: AtomicU32::new(0),
    last: AtomicU32::new(0),
    recoveries: AtomicU32::new(0),
    recover_failures: AtomicU32::new(0),
    recover_max_ms: AtomicU32::new(0),
    write_max_us: AtomicU32::new(0),
};

impl Health {
    pub fn record(&self, stage: Stage, error: Error) {
        let index = ERRORS
            .iter()
            .position(|name| *name == error.name())
            .unwrap_or(0) as u32;
        let code = (stage as u32) << 8 | index;
        let _ = self
            .first
            .compare_exchange(0, code, Ordering::Relaxed, Ordering::Relaxed);
        self.last.store(code, Ordering::Relaxed);
    }

    /// A recovery that took `ms` (the media, and so the main loop, waited).
    pub fn recovered(&self, ok: bool, ms: u64) {
        self.recover_max_ms
            .fetch_max(ms.min(u64::from(u32::MAX)) as u32, Ordering::Relaxed);
        let counter = if ok {
            &self.recoveries
        } else {
            &self.recover_failures
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Recoveries since boot, whether they succeeded or not.
    pub fn recoveries(&self) -> u32 {
        self.recoveries
            .load(Ordering::Relaxed)
            .saturating_add(self.recover_failures.load(Ordering::Relaxed))
    }

    pub fn take_write_max_us(&self) -> u32 {
        self.write_max_us.swap(0, Ordering::Relaxed)
    }

    fn describe(code: u32) -> (&'static str, &'static str) {
        if code == 0 {
            return ("none", "none");
        }
        let stage = STAGES.get((code >> 8) as usize).copied().unwrap_or("none");
        let error = ERRORS
            .get((code & 0xff) as usize)
            .copied()
            .unwrap_or("unknown");
        (stage, error)
    }

    /// `mmc_first=stage:error mmc_last=stage:error mmc_recoveries=n mmc_recover_failures=n mmc_recover_max_ms=n`.
    pub fn write(&self, output: &mut impl core::fmt::Write) -> core::fmt::Result {
        let (first_stage, first_error) = Self::describe(self.first.load(Ordering::Relaxed));
        let (last_stage, last_error) = Self::describe(self.last.load(Ordering::Relaxed));
        write!(
            output,
            "mmc_first={first_stage}:{first_error} mmc_last={last_stage}:{last_error} mmc_recoveries={} mmc_recover_failures={} mmc_recover_max_ms={}",
            self.recoveries.load(Ordering::Relaxed),
            self.recover_failures.load(Ordering::Relaxed),
            self.recover_max_ms.load(Ordering::Relaxed)
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct Report {
    kind: Kind,
    high_capacity: bool,
    rca: u16,
    cache_enabled: bool,
    cid: [u32; 4],
    sectors: u64,
}

#[derive(Clone, Copy)]
enum ResponseLen {
    None,
    Short,
    Long,
}

#[repr(C, align(4))]
struct Descriptor {
    flags: u32,
    sizes: u32,
    buffer: u32,
    next: u32,
}

#[repr(C, align(4))]
struct Sector([u8; 512]);

/// The DMA bounce buffer. It lives in internal RAM, which the IDMAC reaches;
/// callers' buffers may be in PSRAM, which it does not.
#[repr(C, align(4))]
struct Blocks([u8; RUN * 512]);

static BLOCKS: ConstStaticCell<Blocks> = ConstStaticCell::new(Blocks([0; RUN * 512]));

struct Host<'d> {
    _peripheral: SDHOST<'d>,
}

struct Pins<'d> {
    clk: Flex<'d>,
    cmd: Flex<'d>,
    data0: Flex<'d>,
    data1: Flex<'d>,
    data2: Flex<'d>,
    data3: Flex<'d>,
}

impl<'d> Host<'d> {
    fn new(peripheral: SDHOST<'d>) -> Result<Self, Error> {
        let mut host = Self {
            _peripheral: peripheral,
        };
        host.initialize()?;
        Ok(host)
    }

    fn initialize(&mut self) -> Result<(), Error> {
        sdio_host_gate(|system| {
            system
                .perip_clk_en1()
                .modify(|_, w| w.sdio_host_clk_en().set_bit());
            system
                .perip_rst_en1()
                .modify(|_, w| w.sdio_host_rst().set_bit());
            system
                .perip_rst_en1()
                .modify(|_, w| w.sdio_host_rst().clear_bit());
        });

        let r = registers();
        // 160 MHz PLL / 2 = 80 MHz host module clock, matching esp-hal 1.2.1.
        // SAFETY: edge and phase selections from esp-hal 1.2.1, each within its field width.
        r.clk_edge_sel().write(|w| unsafe {
            w.cclkin_edge_drv_sel().bits(1);
            w.cclkin_edge_sam_sel().bits(0);
            w.cclkin_edge_slf_sel().bits(0);
            w.ccllkin_edge_h().bits(0);
            w.ccllkin_edge_l().bits(1);
            w.ccllkin_edge_n().bits(1);
            w.cclk_en().set_bit()
        });
        r.ctrl().modify(|_, w| {
            w.controller_reset().set_bit();
            w.fifo_reset().set_bit();
            w.dma_reset().set_bit()
        });
        poll(COMMAND_TIMEOUT, || {
            let value = r.ctrl().read();
            !value.controller_reset().bit_is_set()
                && !value.fifo_reset().bit_is_set()
                && !value.dma_reset().bit_is_set()
        })?;
        // SAFETY: maximum response (8-bit) and data (24-bit) timeouts fit their fields.
        r.tmout().write(|w| unsafe {
            w.response_timeout().bits(0xff);
            w.data_timeout().bits(0xff_ffff)
        });
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.rintsts().write(|w| unsafe { w.bits(u32::MAX) });
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.idsts().write(|w| unsafe { w.bits(u32::MAX) });
        // SAFETY: zero masks every interrupt source; this driver polls status.
        r.intmask().write(|w| unsafe { w.bits(0) });
        // SAFETY: zero masks every interrupt source; this driver polls status.
        r.idinten().write(|w| unsafe { w.bits(0) });
        r.ctrl().modify(|_, w| w.int_enable().clear_bit());

        self.set_bus_1bit_400khz()
    }

    fn set_bus_1bit_400khz(&mut self) -> Result<(), Error> {
        self.set_bus_width(false);
        self.set_clock(100)
    }

    fn set_bus_width(&mut self, four: bool) {
        // SAFETY: only slot 1's bit changes; other slots' bits are written back unchanged.
        registers().ctype().modify(|rd, w| unsafe {
            let width4 = rd.card_width4().bits() & !(1 << SLOT);
            w.card_width4()
                .bits(width4 | if four { 1 << SLOT } else { 0 });
            w.card_width8().bits(rd.card_width8().bits() & !(1 << SLOT))
        });
    }

    fn set_clock(&mut self, divider: u8) -> Result<(), Error> {
        let r = registers();
        // SAFETY: only slot 1's bit changes; other slots' bits are written back unchanged.
        r.clkena().modify(|rd, w| unsafe {
            w.cclk_enable().bits(rd.cclk_enable().bits() & !(1 << SLOT))
        });
        self.update_clock()?;
        // SAFETY: selects clock source 1 for slot 1 only; other bits are preserved.
        r.clksrc().modify(|rd, w| unsafe {
            let mut value = rd.clksrc().bits() & !0b1100;
            value |= 1 << 2;
            w.clksrc().bits(value)
        });
        // card_clk = 80 MHz / (2 * divider). No card register changes.
        r.clkdiv()
            // SAFETY: divider is 100, 10, 2 or 1 (see bulk clock), within the 8-bit field.
            .modify(|_, w| unsafe { w.clk_divider1().bits(divider) });
        // SAFETY: only slot 1's bit changes; other slots' bits are written back unchanged.
        r.clkena().modify(|rd, w| unsafe {
            w.cclk_enable().bits(rd.cclk_enable().bits() | (1 << SLOT));
            w.lp_enable().bits(rd.lp_enable().bits() | (1 << SLOT))
        });
        self.update_clock()
    }

    fn update_clock(&mut self) -> Result<(), Error> {
        let r = registers();
        // SAFETY: CMDARG holds an arbitrary 32-bit command argument.
        r.cmdarg().write(|w| unsafe { w.bits(0) });
        // SAFETY: CMD fields get a command index below 64 and slot 1; start_cmd hands it to the CIU.
        r.cmd().write(|w| unsafe {
            w.update_clock_registers_only().set_bit();
            w.wait_prvdata_complete().set_bit();
            w.card_number().bits(SLOT);
            w.start_cmd().set_bit()
        });
        wait_command_accepted()
    }

    fn init_clocks(&mut self) -> Result<(), Error> {
        let r = registers();
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.rintsts().write(|w| unsafe { w.bits(EVT_CMD_DONE) });
        // SAFETY: CMDARG holds an arbitrary 32-bit command argument.
        r.cmdarg().write(|w| unsafe { w.bits(0) });
        // SAFETY: CMD fields get a command index below 64 and slot 1; start_cmd hands it to the CIU.
        r.cmd().write(|w| unsafe {
            w.send_initialization().set_bit();
            w.wait_prvdata_complete().set_bit();
            w.card_number().bits(SLOT);
            w.start_cmd().set_bit()
        });
        wait_command_accepted()?;
        poll(COMMAND_TIMEOUT, || {
            r.rintsts().read().bits() & EVT_CMD_DONE != 0
        })?;
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.rintsts().write(|w| unsafe { w.bits(EVT_CMD_DONE) });
        Ok(())
    }

    fn command(
        &mut self,
        index: u8,
        argument: u32,
        response: ResponseLen,
        check_crc: bool,
        wait_complete: bool,
        busy: bool,
    ) -> Result<[u32; 4], Error> {
        let r = registers();
        // RTO can precede the controller's command-done/turnaround phase.
        // Wait for idle before clearing status and starting a new command.
        poll(COMMAND_TIMEOUT, || {
            r.status().read().command_fsm_states().bits() == 0
        })?;
        let consume = EVT_CMD_DONE | EVT_RTO | EVT_RCRC | EVT_RESP_ERR | EVT_HLE;
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.rintsts().write(|w| unsafe { w.bits(consume) });
        // SAFETY: CMDARG holds an arbitrary 32-bit command argument.
        r.cmdarg().write(|w| unsafe { w.bits(argument) });
        // SAFETY: CMD fields get a command index below 64 and slot 1; start_cmd hands it to the CIU.
        r.cmd().write(|w| unsafe {
            w.index().bits(index);
            w.stop_abort_cmd().bit(index == 12);
            w.response_expect()
                .bit(!matches!(response, ResponseLen::None));
            w.response_length()
                .bit(matches!(response, ResponseLen::Long));
            w.check_response_crc().bit(check_crc);
            w.wait_prvdata_complete().bit(wait_complete);
            w.use_hole().set_bit();
            w.card_number().bits(SLOT);
            w.start_cmd().set_bit()
        });
        wait_command_accepted()?;

        let mut status = 0;
        poll(COMMAND_TIMEOUT, || {
            status = r.rintsts().read().bits();
            status & (EVT_CMD_DONE | EVT_RTO | EVT_RCRC | EVT_RESP_ERR) != 0
        })?;
        map_status(status)?;
        let result = read_response(response);
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.rintsts().write(|w| unsafe { w.bits(consume) });
        if busy {
            poll(BUSY_TIMEOUT, || !r.status().read().data_busy().bit_is_set())?;
        }
        Ok(result)
    }

    fn read_sector(&mut self, argument: u32, sector: &mut Sector) -> Result<[u32; 4], Error> {
        self.data_command(17, argument, &mut sector.0, false)
    }

    /// A CMD23-counted CMD18/CMD25 ends on its own, so no CMD12 follows and
    /// the card never reads past the run.
    fn transfer(&mut self, argument: u32, buffer: &mut [u8], write: bool) -> Result<(), Error> {
        let count = buffer.len() / 512;
        let index = match (count, write) {
            (1, false) => 17,
            (1, true) => 24,
            (_, false) => 18,
            (_, true) => 25,
        };
        if count > 1 {
            check_r1(self.command(23, count as u32, ResponseLen::Short, true, false, false)?[0])?;
        }
        self.data_command(index, argument, buffer, write)?;
        Ok(())
    }

    fn reset_card(&mut self) -> Result<(), Error> {
        self.command(0, 0, ResponseLen::None, false, false, false)?;
        // ESP-IDF sdmmc_send_cmd_go_idle_state allows 20ms after CMD0.
        // Do not rely on boot diagnostic USB output to supply reset settling.
        esp_hal::delay::Delay::new().delay_millis(20);
        Ok(())
    }
}

impl Drop for Host<'_> {
    fn drop(&mut self) {
        let r = registers();
        let _ = stop_dma();
        // SAFETY: zero masks every interrupt source; this driver polls status.
        r.intmask().write(|w| unsafe { w.bits(0) });
        // SAFETY: zero masks every interrupt source; this driver polls status.
        r.idinten().write(|w| unsafe { w.bits(0) });
        // SAFETY: only slot 1's bit changes; other slots' bits are written back unchanged.
        r.clkena().modify(|rd, w| unsafe {
            w.cclk_enable().bits(rd.cclk_enable().bits() & !(1 << SLOT));
            w.lp_enable().bits(rd.lp_enable().bits() & !(1 << SLOT))
        });
        let _ = self.update_clock();
        sdio_host_gate(|system| {
            system
                .perip_rst_en1()
                .modify(|_, w| w.sdio_host_rst().set_bit());
            system
                .perip_clk_en1()
                .modify(|_, w| w.sdio_host_clk_en().clear_bit());
        });
    }
}

pub fn open<'d>(
    peripheral: SDHOST<'d>,
    clk: impl Pin + 'd,
    cmd: impl Pin + 'd,
    data0: impl Pin + 'd,
    data1: impl Pin + 'd,
    data2: impl Pin + 'd,
    data3: impl Pin + 'd,
) -> Result<Reader<'d>, Error> {
    let mut pins = Pins {
        clk: Flex::new(clk),
        cmd: Flex::new(cmd),
        data0: Flex::new(data0),
        data1: configure_idle(data1),
        data2: configure_idle(data2),
        data3: configure_idle(data3),
    };
    pins.clk.set_high();
    pins.clk.apply_output_config(&OutputConfig::default());
    pins.clk.set_output_enable(true);
    OutputSignal::SDHOST_CCLK_OUT_2.connect_to(&pins.clk);
    configure_bidir(
        &mut pins.cmd,
        InputSignal::SDHOST_CCMD_IN_2,
        OutputSignal::SDHOST_CCMD_OUT_2,
    );
    configure_bidir(
        &mut pins.data0,
        InputSignal::SDHOST_CDATA_IN_20,
        OutputSignal::SDHOST_CDATA_OUT_20,
    );

    let mut host = Host::new(peripheral)?;
    log::info!(target: "mmc", "CYCLING_SDMMC stage=host_ready");
    host.init_clocks()?;
    log::info!(target: "mmc", "CYCLING_SDMMC stage=idle_clocks_sent");
    host.reset_card()?;
    log::info!(target: "mmc", "CYCLING_SDMMC stage=cmd0_sent");
    let report = match identify_sd(&mut host)? {
        Some(report) => {
            log::info!(target: "mmc", "CYCLING_SDMMC stage=sd_identified");
            Ok(report)
        }
        None => {
            log::info!(target: "mmc", "CYCLING_SDMMC stage=sd_unsupported trying=mmc");
            host.reset_card()?;
            identify_mmc(&mut host)
        }
    };
    let report = report?;
    Ok(Reader {
        host,
        pins,
        blocks: BLOCKS.take(),
        report,
        failed: false,
        reads: 0,
        failures: 0,
        last_read_us: 0,
        clock_hz: 400_000,
        bus_width: 1,
        high_speed: false,
    })
}

/// Host and pin tokens remain owned for the complete media lifetime. All DMA
/// buffers are internal RAM (the stack, or `BLOCKS`), never caller-owned
/// external RAM.
pub struct Reader<'d> {
    host: Host<'d>,
    pins: Pins<'d>,
    blocks: &'static mut Blocks,
    report: Report,
    failed: bool,
    reads: u32,
    failures: u32,
    last_read_us: u64,
    clock_hz: u32,
    bus_width: u8,
    high_speed: bool,
}
impl Reader<'_> {
    /// Bring an identified card from one-bit 400 kHz to its working bus: an
    /// MMC to four bits at 40 MHz, or 20 MHz without high-speed SDR; an SD
    /// card to one bit at 20 MHz. Failure locks media access until `recover`,
    /// which configures again.
    pub fn configure(&mut self) -> Result<(), device_api::bulk::Error> {
        if self.failed {
            return Err(device_api::bulk::Error::Failed);
        }
        let result = match self.report.kind {
            Kind::Sd => self.host.set_clock(2).map(|()| self.clock_hz = 20_000_000),
            Kind::Mmc => self.widen(),
        };
        result.map_err(|error| {
            self.failed = true;
            self.failures = self.failures.saturating_add(1);
            HEALTH.record(Stage::Clock, error);
            log::warn!(target: "mmc", "configure failed error={:?}; recover required", error);
            device_api::bulk::Error::Failed
        })
    }

    fn widen(&mut self) -> Result<(), Error> {
        let mut before = Sector([0; 512]);
        let mut after = Sector([0; 512]);
        let mut ext_csd = Sector([0; 512]);
        self.ready()?;
        self.host.read_sector(0, &mut before)?;
        self.host.read_sector_command(8, 0, &mut ext_csd)?;
        let fields = |ext_csd: &Sector| {
            let e = &ext_csd.0;
            let card_type = e[EXT_CSD_CARD_TYPE];
            [
                e[EXT_CSD_REV],
                e[EXT_CSD_CSD_STRUCTURE],
                card_type,
                e[EXT_CSD_SEC_FEATURE_SUPPORT],
                e[EXT_CSD_SEC_COUNT],
                e[EXT_CSD_SEC_COUNT + 1],
                e[EXT_CSD_SEC_COUNT + 2],
                e[EXT_CSD_SEC_COUNT + 3],
            ]
        };
        let identity = fields(&ext_csd);
        let high_speed = ext_csd.0[EXT_CSD_CARD_TYPE] & CARD_TYPE_HS_52 != 0;
        // ESP-IDF v5.5 sdmmc_init_mmc_read_ext_csd: the low (four-bit) nibble
        // of PWR_CL_52_360 above 26 MHz, of PWR_CL_26_360 at or below it, for
        // the 3.3 V rail. POWER_CLASS is volatile and changes no voltage.
        let class_byte = if high_speed {
            EXT_CSD_PWR_CL_52_360
        } else {
            EXT_CSD_PWR_CL_26_360
        };
        let power_class = ext_csd.0[class_byte] & 0x0f;
        let power_class_at = usize::from(EXT_CSD_POWER_CLASS);
        if ext_csd.0[power_class_at] != power_class {
            self.switch(EXT_CSD_POWER_CLASS, power_class)?;
        }
        // BUS_WIDTH is write-only, so the reads below on four lanes prove it.
        self.switch(EXT_CSD_BUS_WIDTH, BUS_WIDTH_4_SDR)?;
        self.pins.connect_four_bit();
        self.host.set_bus_width(true);
        self.bus_width = 4;
        if high_speed {
            self.switch(EXT_CSD_HS_TIMING, 1)?;
            self.host.set_clock(1)?;
            self.clock_hz = 40_000_000;
            self.high_speed = true;
        } else {
            self.host.set_clock(2)?;
            self.clock_hz = 20_000_000;
        }
        self.host.read_sector_command(8, 0, &mut ext_csd)?;
        if ext_csd.0[power_class_at] != power_class
            || ext_csd.0[usize::from(EXT_CSD_HS_TIMING)] != u8::from(high_speed)
            || fields(&ext_csd) != identity
        {
            return Err(Error::Readback);
        }
        self.host.read_sector(0, &mut after)?;
        if after.0 != before.0 {
            return Err(Error::Readback);
        }
        Ok(())
    }

    fn switch(&mut self, index: u8, value: u8) -> Result<(), Error> {
        let argument = SWITCH_WRITE_BYTE
            | u32::from(index) << 16
            | u32::from(value) << 8
            | SWITCH_COMMAND_SET_NORMAL;
        check_r1(
            self.host
                .command(6, argument, ResponseLen::Short, true, true, true)?[0],
        )?;
        self.ready()
    }

    fn run_address(&self, sector: u64, count: usize) -> Result<u32, device_api::bulk::Error> {
        if self.failed {
            return Err(device_api::bulk::Error::Failed);
        }
        let last = sector
            .checked_add(count as u64 - 1)
            .ok_or(device_api::bulk::Error::Range)?;
        firmware_services::bulk::address(last, self.report.sectors, self.report.high_capacity)?;
        firmware_services::bulk::address(sector, self.report.sectors, self.report.high_capacity)
    }

    fn pieces(
        &self,
        address: u32,
        count: usize,
    ) -> impl Iterator<Item = (u32, core::ops::Range<usize>)> + use<> {
        let step = if self.report.high_capacity { 1 } else { 512 };
        // CMD23 is optional on SD cards; every eMMC has it.
        let longest = match self.report.kind {
            Kind::Mmc => RUN,
            Kind::Sd => 1,
        };
        (0..count).step_by(longest).map(move |at| {
            let end = (at + longest).min(count);
            (address + at as u32 * step, at * 512..end * 512)
        })
    }

    fn read_run(&mut self, sector: u64, output: &mut [u8]) -> Result<(), device_api::bulk::Error> {
        let count = device_api::bulk::sectors_mut(output)?.len();
        let address = self.run_address(sector, count)?;
        let started = Instant::now();
        let mut result = Ok(());
        for (address, bytes) in self.pieces(address, count) {
            let blocks = &mut self.blocks.0[..bytes.len()];
            result = self.host.transfer(address, blocks, false);
            if result.is_err() {
                break;
            }
            output[bytes].copy_from_slice(blocks);
        }
        self.last_read_us = started.elapsed().as_micros();
        if let Err(error) = result {
            self.failed = true;
            self.failures = self.failures.saturating_add(1);
            HEALTH.record(Stage::Read, error);
            log::warn!(target: "mmc", "read failed error={:?}; recover before another read", error);
            return Err(device_api::bulk::Error::Failed);
        }
        self.reads = self.reads.saturating_add(count as u32);
        Ok(())
    }

    fn write_verified(&mut self, sector: u64, input: &[u8]) -> Result<(), device_api::bulk::Error> {
        super::sdmmc_probe::refuse_writes_while_cached(self.report.cache_enabled)?;
        let count = device_api::bulk::sectors(input)?.len();
        let address = self.run_address(sector, count)?;
        let started = Instant::now();
        let mut result = Ok(());
        for (address, bytes) in self.pieces(address, count) {
            let expected = &input[bytes];
            result = (|| {
                let blocks = &mut self.blocks.0[..expected.len()];
                blocks.copy_from_slice(expected);
                self.host.transfer(address, blocks, true)?;
                self.ready()?;
                let blocks = &mut self.blocks.0[..expected.len()];
                self.host.transfer(address, blocks, false)?;
                if *blocks != *expected {
                    return Err(Error::Readback);
                }
                Ok(())
            })();
            if result.is_err() {
                break;
            }
        }
        let took = started.elapsed().as_micros().min(u64::from(u32::MAX)) as u32;
        HEALTH.write_max_us.fetch_max(took, Ordering::Relaxed);
        self.complete(result)
    }

    fn complete(&mut self, result: Result<(), Error>) -> Result<(), device_api::bulk::Error> {
        result.map_err(|error| {
            self.failed = true;
            self.failures = self.failures.saturating_add(1);
            HEALTH.record(Stage::Transfer, error);
            log::warn!(target: "mmc", "transfer failed error={:?}; recover required", error);
            device_api::bulk::Error::Failed
        })
    }

    fn ready(&mut self) -> Result<(), Error> {
        poll(BUSY_TIMEOUT, || {
            !registers().status().read().data_busy().bit_is_set()
        })?;
        let started = Instant::now();
        loop {
            let status = self.host.command(
                13,
                u32::from(self.report.rca) << 16,
                ResponseLen::Short,
                true,
                false,
                false,
            )?[0];
            check_r1(status)?;
            // READY_FOR_DATA and CURRENT_STATE == TRAN, not merely DATA_OVER.
            if status & (1 << 8) != 0 && (status >> 9) & 15 == 4 {
                return Ok(());
            }
            if started.elapsed() >= BUSY_TIMEOUT {
                return Err(Error::Timeout);
            }
        }
    }
}

impl device_api::bulk::ReadWrite for Reader<'_> {
    fn entropy(&mut self) -> u64 {
        0
    }
    fn owned_info(&mut self) -> Result<device_api::bulk::OwnedInfo, device_api::bulk::Error> {
        super::sdmmc_probe::refuse_writes_while_cached(self.report.cache_enabled)?;
        let sectors = device_api::bulk::Read::info(self)?.sectors;
        Ok(device_api::bulk::OwnedInfo {
            start_sector: 0,
            sectors,
            sector_size: 512,
        })
    }
    fn owned_read(
        &mut self,
        sector: u64,
        output: &mut [u8],
    ) -> Result<(), device_api::bulk::Error> {
        self.read_run(sector, output)
    }
    fn owned_write(&mut self, sector: u64, input: &[u8]) -> Result<(), device_api::bulk::Error> {
        self.write_verified(sector, input)
    }
}

impl device_api::bulk::Read for Reader<'_> {
    fn info(&self) -> Result<device_api::bulk::Info, device_api::bulk::Error> {
        if self.failed {
            return Err(device_api::bulk::Error::Failed);
        }
        Ok(device_api::bulk::Info {
            sectors: self.report.sectors,
            sector_size: 512,
            clock_hz: self.clock_hz,
            bus_width: self.bus_width,
            reads: self.reads,
            failures: self.failures,
            last_read_us: self.last_read_us,
        })
    }
    fn read(&mut self, sector: u64, output: &mut [u8; 512]) -> Result<(), device_api::bulk::Error> {
        self.read_run(sector, output)
    }
    fn clock(&mut self, hz: u32) -> Result<(), device_api::bulk::Error> {
        let divider = match hz {
            400_000 => 100,
            4_000_000 => 10,
            20_000_000 => 2,
            40_000_000 if self.high_speed => 1,
            _ => return Err(device_api::bulk::Error::Range),
        };
        if self.failed {
            return Err(device_api::bulk::Error::Failed);
        }
        if let Err(error) = self.host.set_clock(divider) {
            HEALTH.record(Stage::Clock, error);
            self.failed = true;
            self.failures = self.failures.saturating_add(1);
            return Err(device_api::bulk::Error::Failed);
        }
        self.clock_hz = hz;
        Ok(())
    }
    fn recover(&mut self) -> Result<(), device_api::bulk::Error> {
        self.failed = true;
        // CMD0 uses CMD only and resets the card's volatile bus width.
        self.pins.idle_extra_data();
        self.bus_width = 1;
        self.high_speed = false;
        let result = (|| {
            self.host.initialize()?;
            self.host.init_clocks()?;
            self.host.reset_card()?;
            match self.report.kind {
                Kind::Mmc => identify_mmc(&mut self.host),
                Kind::Sd => identify_sd(&mut self.host)?.ok_or(Error::InterfaceCondition),
            }
        })();
        let report = result.map_err(|error| {
            HEALTH.record(Stage::Recover, error);
            device_api::bulk::Error::Failed
        })?;
        // A changed medium cannot silently replace the one selected at boot.
        if report.cid != self.report.cid || report.sectors != self.report.sectors {
            HEALTH.record(Stage::Recover, Error::Readback);
            return Err(device_api::bulk::Error::Failed);
        }
        self.report = report;
        self.clock_hz = 400_000;
        self.failed = false;
        self.configure()
    }
}

impl Pins<'_> {
    fn connect_four_bit(&mut self) {
        configure_bidir(
            &mut self.data1,
            InputSignal::SDHOST_CDATA_IN_21,
            OutputSignal::SDHOST_CDATA_OUT_21,
        );
        configure_bidir(
            &mut self.data2,
            InputSignal::SDHOST_CDATA_IN_22,
            OutputSignal::SDHOST_CDATA_OUT_22,
        );
        configure_bidir(
            &mut self.data3,
            InputSignal::SDHOST_CDATA_IN_23,
            OutputSignal::SDHOST_CDATA_OUT_23,
        );
    }

    fn idle_extra_data(&mut self) {
        for (pin, input, output) in [
            (
                &mut self.data1,
                InputSignal::SDHOST_CDATA_IN_21,
                OutputSignal::SDHOST_CDATA_OUT_21,
            ),
            (
                &mut self.data2,
                InputSignal::SDHOST_CDATA_IN_22,
                OutputSignal::SDHOST_CDATA_OUT_22,
            ),
            (
                &mut self.data3,
                InputSignal::SDHOST_CDATA_IN_23,
                OutputSignal::SDHOST_CDATA_OUT_23,
            ),
        ] {
            output.disconnect_from(pin);
            input.connect_to(&esp_hal::gpio::Level::High);
            pin.set_output_enable(false);
            pin.apply_input_config(&InputConfig::default().with_pull(Pull::Up));
            pin.set_input_enable(true);
        }
    }
}

impl Drop for Pins<'_> {
    fn drop(&mut self) {
        self.idle_extra_data();
        OutputSignal::SDHOST_CCLK_OUT_2.disconnect_from(&self.clk);
        OutputSignal::SDHOST_CCMD_OUT_2.disconnect_from(&self.cmd);
        OutputSignal::SDHOST_CDATA_OUT_20.disconnect_from(&self.data0);
        InputSignal::SDHOST_CCMD_IN_2.connect_to(&esp_hal::gpio::Level::Low);
        InputSignal::SDHOST_CDATA_IN_20.connect_to(&esp_hal::gpio::Level::Low);
        self.clk.set_output_enable(false);
        self.cmd.set_output_enable(false);
        self.cmd.set_input_enable(false);
        self.data0.set_output_enable(false);
        self.data0.set_input_enable(false);
        self.data1.set_input_enable(false);
        self.data2.set_input_enable(false);
        self.data3.set_input_enable(false);
    }
}

fn configure_bidir(pin: &mut Flex<'_>, input: InputSignal, output: OutputSignal) {
    pin.set_high();
    pin.apply_output_config(
        &OutputConfig::default()
            .with_pull(Pull::Up)
            .with_drive_mode(DriveMode::PushPull),
    );
    pin.apply_input_config(&InputConfig::default().with_pull(Pull::Up));
    pin.set_output_enable(true);
    pin.set_input_enable(true);
    input.connect_to(pin);
    output.connect_to(pin);
}

fn configure_idle<'d>(pin: impl Pin + 'd) -> Flex<'d> {
    let mut pin = Flex::new(pin);
    pin.apply_input_config(&InputConfig::default().with_pull(Pull::Up));
    pin.set_output_enable(false);
    pin.set_input_enable(true);
    pin
}

fn identify_sd(host: &mut Host<'_>) -> Result<Option<Report>, Error> {
    match host.command(8, 0x1aa, ResponseLen::Short, true, false, false) {
        Ok(interface) if interface[0] & 0xfff != 0x1aa => {
            return Err(Error::InterfaceCondition);
        }
        Ok(_) => log::info!(target: "mmc", "CYCLING_SDMMC stage=sd_cmd8_ok"),
        Err(Error::ResponseTimeout) => {
            log::info!(target: "mmc", "CYCLING_SDMMC stage=sd_cmd8_legacy_or_unsupported")
        }
        Err(error) => return Err(error),
    }
    let start = Instant::now();
    let first_app = match host.command(55, 0, ResponseLen::Short, true, false, false) {
        Ok(response) => response[0],
        Err(Error::ResponseTimeout) => return Ok(None),
        Err(error) => return Err(error),
    };
    if check_app_command(first_app).is_err() {
        return Ok(None);
    }
    log::info!(target: "mmc", "CYCLING_SDMMC stage=sd_cmd55_ok");
    let mut value = match host.command(41, 0x40ff_8000, ResponseLen::Short, false, false, false) {
        Ok(response) => response[0],
        Err(Error::ResponseTimeout) => return Ok(None),
        Err(error) => return Err(error),
    };
    let ocr = loop {
        if value & (1 << 31) != 0 {
            break value;
        }
        if start.elapsed() >= INIT_TIMEOUT {
            return Err(Error::InitializationTimeout);
        }
        let app = host.command(55, 0, ResponseLen::Short, true, false, false)?[0];
        check_app_command(app)?;
        value = host.command(41, 0x40ff_8000, ResponseLen::Short, false, false, false)?[0];
    };
    let cid = host.command(2, 0, ResponseLen::Long, true, false, false)?;
    let rca_response = host.command(3, 0, ResponseLen::Short, true, false, false)?[0];
    let rca = check_r6(rca_response)?;
    let csd = host.command(
        9,
        u32::from(rca) << 16,
        ResponseLen::Long,
        true,
        false,
        false,
    )?;
    let sectors = sd_sector_count(csd)?;
    check_r1(
        host.command(
            7,
            u32::from(rca) << 16,
            ResponseLen::Short,
            true,
            true,
            true,
        )?[0],
    )?;
    let high_capacity = ocr & (1 << 30) != 0;
    if !high_capacity {
        check_r1(host.command(16, 512, ResponseLen::Short, true, true, false)?[0])?;
    }
    read_report(host, Kind::Sd, high_capacity, rca, cid, sectors, false).map(Some)
}

fn identify_mmc(host: &mut Host<'_>) -> Result<Report, Error> {
    log::info!(target: "mmc", "CYCLING_SDMMC stage=mmc_cmd1_start");
    let start = Instant::now();
    let ocr = loop {
        let value = host.command(1, 0x40ff_8080, ResponseLen::Short, false, false, false)?[0];
        if value & (1 << 31) != 0 {
            break value;
        }
        if start.elapsed() >= INIT_TIMEOUT {
            return Err(Error::InitializationTimeout);
        }
    };
    let cid = host.command(2, 0, ResponseLen::Long, true, false, false)?;
    let rca = 1u16;
    check_r1(
        host.command(
            3,
            u32::from(rca) << 16,
            ResponseLen::Short,
            true,
            false,
            false,
        )?[0],
    )?;
    // CMD9 stays in the identification sequence (stand-by state, before CMD7);
    // MMC capacity comes from EXT_CSD, so the CSD itself is not needed.
    host.command(
        9,
        u32::from(rca) << 16,
        ResponseLen::Long,
        true,
        false,
        false,
    )?;
    check_r1(
        host.command(
            7,
            u32::from(rca) << 16,
            ResponseLen::Short,
            true,
            true,
            true,
        )?[0],
    )?;

    // MMC CMD8 reads EXT_CSD. It is read-only; unlike a high-level acquire
    // helper this probe never issues CMD6 bus-width or partition writes.
    let mut ext_csd = Sector([0; 512]);
    host.read_sector_command(8, 0, &mut ext_csd)?;
    let sectors = u32::from_le_bytes(ext_csd.0[212..216].try_into().unwrap()) as u64;
    if sectors == 0 {
        return Err(ProtocolError::Capacity.into());
    }
    read_report(
        host,
        Kind::Mmc,
        ocr & (1 << 30) != 0,
        rca,
        cid,
        sectors,
        ext_csd.0[33] != 0,
    )
}

impl Host<'_> {
    fn read_sector_command(
        &mut self,
        index: u8,
        argument: u32,
        sector: &mut Sector,
    ) -> Result<[u32; 4], Error> {
        if index == 17 {
            return self.read_sector(argument, sector);
        }
        // MMC EXT_CSD uses the same single-block data phase with CMD8.
        self.data_command(index, argument, &mut sector.0, false)
    }

    fn data_command(
        &mut self,
        index: u8,
        argument: u32,
        buffer: &mut [u8],
        write: bool,
    ) -> Result<[u32; 4], Error> {
        let r = registers();
        // RTO can precede the controller's command-done/turnaround phase.
        // Wait for idle before clearing status and starting a new command.
        poll(COMMAND_TIMEOUT, || {
            r.status().read().command_fsm_states().bits() == 0
        })?;
        stop_dma()?;
        r.ctrl().modify(|_, w| w.fifo_reset().set_bit());
        poll(COMMAND_TIMEOUT, || {
            !r.ctrl().read().fifo_reset().bit_is_set()
        })?;
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.rintsts().write(|w| unsafe { w.bits(u32::MAX) });
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.idsts().write(|w| unsafe { w.bits(u32::MAX) });
        // SAFETY: 512-byte blocks, the only size this driver transfers.
        r.blksiz().write(|w| unsafe { w.bits(512) });
        // SAFETY: whole sectors, at most RUN of them, within the 32-bit count.
        r.bytcnt().write(|w| unsafe { w.bits(buffer.len() as u32) });
        let mut descriptor = Descriptor {
            flags: DESC_OWN | DESC_CHAINED | DESC_FIRST | DESC_LAST,
            // At most RUN * 512 = 4096 bytes, within the 13-bit buffer size.
            sizes: buffer.len() as u32,
            buffer: buffer.as_mut_ptr() as u32,
            next: 0,
        };
        compiler_fence(Ordering::SeqCst);
        enable_dma(&mut descriptor as *mut Descriptor as u32);
        // SAFETY: any write asks the IDMAC to re-read the descriptor it now owns.
        r.pldmnd().write(|w| unsafe { w.bits(1) });
        let result = (|| {
            // SAFETY: CMDARG holds an arbitrary 32-bit command argument.
            r.cmdarg().write(|w| unsafe { w.bits(argument) });
            // SAFETY: CMD fields get a command index below 64 and slot 1; start_cmd hands it to the CIU.
            r.cmd().write(|w| unsafe {
                w.index().bits(index);
                w.response_expect().set_bit();
                w.check_response_crc().set_bit();
                w.data_expected().set_bit();
                w.read_write().bit(write);
                w.wait_prvdata_complete().set_bit();
                w.use_hole().set_bit();
                w.card_number().bits(SLOT);
                w.start_cmd().set_bit()
            });
            wait_command_accepted()?;
            let mut status = 0;
            poll(COMMAND_TIMEOUT, || {
                status = r.rintsts().read().bits();
                status & (EVT_CMD_DONE | EVT_RTO | EVT_RCRC | EVT_RESP_ERR | EVT_HLE) != 0
            })?;
            map_status(status)?;
            let response = read_response(ResponseLen::Short);
            check_r1(response[0])?;
            poll(BUSY_TIMEOUT, || {
                status = r.rintsts().read().bits();
                let idmac = r.idsts().read();
                status
                    & (EVT_DATA_OVER
                        | EVT_RTO
                        | EVT_RCRC
                        | EVT_RESP_ERR
                        | EVT_DCRC
                        | EVT_DTO
                        | EVT_HTO
                        | EVT_SBE
                        | EVT_EBE
                        | EVT_FRUN)
                    != 0
                    || idmac.fbe().bit_is_set()
                    || idmac.du().bit_is_set()
            })?;
            if r.idsts().read().fbe().bit_is_set() || r.idsts().read().du().bit_is_set() {
                return Err(Error::Dma);
            }
            map_status(status)?;
            if status & EVT_DATA_OVER == 0 {
                return Err(Error::DataTimeout);
            }
            // DATA_OVER is a card-side event. Wait for IDMAC to release the
            // descriptor before resetting DMA or exposing the received bytes.
            // SAFETY: descriptor is a live local for this whole function; a volatile read observes the IDMAC clearing DESC_OWN.
            poll(COMMAND_TIMEOUT, || unsafe {
                core::ptr::read_volatile(core::ptr::addr_of!(descriptor.flags)) & DESC_OWN == 0
            })?;
            Ok(response)
        })();
        let cleanup = stop_dma();
        compiler_fence(Ordering::SeqCst);
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.rintsts().write(|w| unsafe { w.bits(u32::MAX) });
        // SAFETY: write-1-to-clear status register; set bits only clear pending events.
        r.idsts().write(|w| unsafe { w.bits(u32::MAX) });
        cleanup?;
        result
    }
}

fn read_report(
    host: &mut Host<'_>,
    kind: Kind,
    high_capacity: bool,
    rca: u16,
    cid: [u32; 4],
    sectors: u64,
    cache_enabled: bool,
) -> Result<Report, Error> {
    if sectors == 0 || sectors > u64::from(u32::MAX) {
        return Err(ProtocolError::Capacity.into());
    }
    let mut first = Sector([0; 512]);
    let mut repeated = Sector([0; 512]);
    let mut last = Sector([0; 512]);
    let address = |sector: u64| -> Result<u32, Error> {
        let value = if high_capacity {
            sector
        } else {
            sector.checked_mul(512).ok_or(ProtocolError::Capacity)?
        };
        value
            .try_into()
            .map_err(|_| Error::Protocol(ProtocolError::Capacity))
    };
    host.read_sector(address(0)?, &mut first)?;
    host.read_sector(address(0)?, &mut repeated)?;
    host.read_sector(address(sectors - 1)?, &mut last)?;
    if first.0 != repeated.0 {
        return Err(Error::Readback);
    }
    Ok(Report {
        kind,
        high_capacity,
        rca,
        cache_enabled,
        cid,
        sectors,
    })
}

/// Read-modify-write the SDIO host clock/reset bits in SYSTEM.
///
/// PERIP_CLK_EN1/PERIP_RST_EN1 are shared with peripherals esp-hal gates under
/// its own private lock, which this code cannot take. The other core is parked
/// where it holds no lock, so it is not inside that lock either, and the
/// critical section keeps this core's code and interrupts out.
fn sdio_host_gate(update: impl FnOnce(&esp32s3::system::RegisterBlock)) {
    let _parked = crate::cores::park();
    critical_section::with(|_| {
        // SAFETY: SYSTEM is a fixed register block. The caller changes only the
        // SDIO host bits, and the critical section serializes the
        // read-modify-write against other writers of these shared registers.
        update(unsafe { &*esp32s3::SYSTEM::ptr() })
    });
}

fn registers() -> &'static esp32s3::sdhost::RegisterBlock {
    // SAFETY: SDHOST is a fixed register block. Host owns the SDHOST token for the media lifetime, so this module is its only user.
    unsafe { &*esp32s3::SDHOST::ptr() }
}

fn poll(timeout: Duration, mut condition: impl FnMut() -> bool) -> Result<(), Error> {
    let start = Instant::now();
    while !condition() {
        if start.elapsed() >= timeout {
            return Err(Error::Timeout);
        }
    }
    Ok(())
}

fn wait_command_accepted() -> Result<(), Error> {
    let r = registers();
    let start = Instant::now();
    while r.cmd().read().start_cmd().bit_is_set() {
        if r.rintsts().read().bits() & EVT_HLE != 0 {
            // SAFETY: write-1-to-clear status register; set bits only clear pending events.
            r.rintsts().write(|w| unsafe { w.bits(EVT_HLE) });
            return Err(Error::HardwareLocked);
        }
        if start.elapsed() >= COMMAND_TIMEOUT {
            return Err(Error::Timeout);
        }
    }
    Ok(())
}

fn map_status(status: u32) -> Result<(), Error> {
    if status & EVT_HLE != 0 {
        Err(Error::HardwareLocked)
    } else if status & EVT_RTO != 0 {
        Err(Error::ResponseTimeout)
    } else if status & EVT_RCRC != 0 {
        Err(Error::ResponseCrc)
    } else if status & EVT_RESP_ERR != 0 {
        Err(Error::Response)
    } else if status & (EVT_DTO | EVT_HTO) != 0 {
        Err(Error::DataTimeout)
    } else if status & (EVT_DCRC | EVT_EBE) != 0 {
        Err(Error::DataCrc)
    } else if status & EVT_SBE != 0 {
        Err(Error::StartBit)
    } else if status & EVT_FRUN != 0 {
        Err(Error::Fifo)
    } else {
        Ok(())
    }
}

fn read_response(response: ResponseLen) -> [u32; 4] {
    let r = registers();
    match response {
        ResponseLen::None => [0; 4],
        ResponseLen::Short => [r.resp0().read().bits(), 0, 0, 0],
        ResponseLen::Long => [
            r.resp0().read().bits(),
            r.resp1().read().bits(),
            r.resp2().read().bits(),
            r.resp3().read().bits(),
        ],
    }
}

fn enable_dma(descriptor: u32) {
    let r = registers();
    r.ctrl()
        // SAFETY: sets the documented DMA enable bits; all other CTRL bits are preserved.
        .modify(|rd, w| unsafe { w.bits(rd.bits() | CTRL_DMA_ENABLE | CTRL_USE_INTERNAL_DMA) });
    r.bmod().modify(|_, w| w.swr().set_bit());
    // SAFETY: zero masks every interrupt source; this driver polls status.
    r.idinten().write(|w| unsafe { w.bits(0) });
    // SAFETY: descriptor points at a stack descriptor that data_command keeps alive until stop_dma (or a module reset) releases the IDMAC.
    r.dbaddr().write(|w| unsafe { w.bits(descriptor) });
    r.bmod().modify(|_, w| {
        w.de().set_bit();
        w.fb().set_bit()
    });
}

fn stop_dma() -> Result<(), Error> {
    let r = registers();
    // SAFETY: zero masks every interrupt source; this driver polls status.
    r.idinten().write(|w| unsafe { w.bits(0) });
    r.bmod().modify(|_, w| {
        w.de().clear_bit();
        w.fb().clear_bit()
    });
    r.ctrl()
        // SAFETY: clears the documented internal-DMA bit; all other CTRL bits are preserved.
        .modify(|rd, w| unsafe { w.bits(rd.bits() & !CTRL_USE_INTERNAL_DMA) });
    r.ctrl().modify(|_, w| w.dma_reset().set_bit());
    match poll(COMMAND_TIMEOUT, || {
        !r.ctrl().read().dma_reset().bit_is_set()
    }) {
        Ok(()) => Ok(()),
        Err(error) => {
            // A module reset is the final fail-closed barrier before a
            // stack-backed descriptor or buffer can leave scope.
            sdio_host_gate(|system| {
                system
                    .perip_rst_en1()
                    .modify(|_, w| w.sdio_host_rst().set_bit());
            });
            Err(error)
        }
    }
}
