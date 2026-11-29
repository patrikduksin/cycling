//! BLE: one sensor as central (discovery, bounded notification bytes), and
//! beside it the phone's sync channel as peripheral.
//!
//! The phone link advertises the sync service whenever the device holds a
//! pairing and no phone holds the link, whatever the application listens
//! to; the scan response carries the pairing's id, so the phone tells
//! its own device apart. The phone reads the L2CAP PSM from the service and
//! opens a channel that `exchange::serve_channel` seals and serves. It runs
//! on its own connection beside the sensor's, so opening it costs the rider
//! no sensor. A new pairing ends the link the old one made, and a connection
//! that proves no key within `PROOF` is let go, so a stranger cannot hold the
//! one phone link.

use bt_hci::cmd::le::LeSetAdvEnable;
use bt_hci::cmd::le::LeSetScanEnable;
use bt_hci::cmd::le::LeSetScanParams;
use bt_hci::controller::ControllerCmdSync;
use core::cell::RefCell;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::AtomicI32;
use core::sync::atomic::AtomicU32;
use core::sync::atomic::Ordering;
use critical_section::Mutex;
use embassy_futures::select::Either;
use embassy_futures::select::Either3;
use embassy_futures::select::Either4;
use embassy_futures::select::select;
use embassy_futures::select::select3;
use embassy_futures::select::select4;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::Duration;
use embassy_time::Instant;
use embassy_time::Timer;
use esp_hal::peripherals::BT;
use esp_radio::ble::controller::BleConnector;
use firmware_services::connectivity::Reconnect;
use trouble_host::prelude::*;

use crate::drivers::bonding;
use crate::drivers::exchange;
use crate::drivers::radio_control::DISCOVERIES;
use crate::drivers::radio_control::Shared;
use device_api::ble_transport::BatteryLevel;
use device_api::ble_transport::Discovery;
use device_api::ble_transport::Link;
use device_api::ble_transport::Operation as BleOperation;
use device_api::ble_transport::Packet;
use device_api::ble_transport::Selection;
use device_api::ble_transport::Snapshot;
use device_api::connectivity::ControlError;
use device_api::connectivity::ControlStatus;
use device_api::connectivity::Text;
use device_api::observation::Availability;
use device_api::observation::Error;
use device_api::power::PeripheralState;
use device_api::server::{Bond, Pairing, PhoneLink};

type BleController = ExternalController<BleConnector<'static>, 10>;
type BleStack<'s> = Stack<'s, BleController, DefaultPacketPool>;
type BleCentral<'s> = Central<'s, BleController, DefaultPacketPool>;
type BlePeripheral<'s> = Peripheral<'s, BleController, DefaultPacketPool>;

/// Power, command admission and discoveries. Cancelled connects and failed
/// disconnects mark it uncertain for the rest of the boot; see `radio_control`.
static CONTROL: Shared<BleOperation, Discovery> = Shared::new();

pub fn power_status() -> PeripheralState {
    CONTROL.with(|c| c.power())
}
pub fn power_request(suspend: bool) -> Result<(), Error> {
    CONTROL.power_request(suspend, || {})
}
pub fn control() -> ControlStatus {
    CONTROL.with(|c| c.status())
}
pub fn discoveries() -> [Option<Discovery>; DISCOVERIES] {
    CONTROL.discoveries()
}
pub fn request(operation: BleOperation) -> Result<(), Error> {
    let _access = crate::capabilities::power::ACCESS.enter()?;
    CONTROL.request(operation)
}

static SELECTION: Mutex<RefCell<Option<Selection>>> = Mutex::new(RefCell::new(None));
static PACKETS: Channel<CriticalSectionRawMutex, Packet, 4> = Channel::new();
pub fn take_packet() -> Option<Packet> {
    PACKETS.try_receive().ok()
}

/// The newest Battery Level read; one value, since it changes over hours.
static BATTERY: Mutex<RefCell<Option<BatteryLevel>>> = Mutex::new(RefCell::new(None));
pub fn take_battery() -> Option<BatteryLevel> {
    critical_section::with(|cs| BATTERY.borrow_ref_mut(cs).take())
}

const BATTERY_SERVICE: u16 = 0x180f;
const BATTERY_LEVEL: u16 = 0x2a19;
/// A battery drains over hours, so a minute-old reading is as good as a
/// notification and costs no second subscription.
const BATTERY_REREAD_MS: u64 = 60_000;
/// One bound for each battery step, so a slow peer cannot starve notifications.
const BATTERY_STEP: Duration = Duration::from_secs(2);

/// The sensor, and the phone beside it.
const CONNECTIONS: usize = 2;
const CHANNELS: usize = 2;
const PHONE_NAME: &[u8] = b"VANA";
/// The L2CAP PSM the phone opens its channel on, published in `SyncService`.
const SYNC_PSM: u16 = 0x0081;
/// The sync service's UUID, little-endian as advertised.
const SYNC_SERVICE_LE: [u8; 16] = [
    0x06, 0xc6, 0x06, 0xc6, 0x06, 0xc6, 0x6b, 0x6e, 0x69, 0x4c, 0x01, 0x00, 0x41, 0x4e, 0x41, 0x56,
];
/// Advertising this slowly costs little power and still finds the phone
/// within a few seconds: one of the intervals Apple's accessory guidelines
/// name.
const PHONE_INTERVAL: Duration = Duration::from_micros(417_500);
/// For `FAST_ADVERTISING` after boot and after the link drops, the phone's
/// pending connect finds the device at once.
const FAST_INTERVAL: Duration = Duration::from_millis(20);
const FAST_ADVERTISING: Duration = Duration::from_secs(30);
/// A frame to the phone that waits this long for credit: the phone stopped
/// reading, so its channel ends; the link stays.
const STALL: Duration = Duration::from_secs(20);
/// How often an unacknowledged revision is told again while no channel is
/// open and no ride holds what the phone would pull.
const REMIND: Duration = Duration::from_secs(30);
/// A connection must open a channel and a frame under the pairing's key
/// within this long, or it is let go. Not a liveness timer: a proved link
/// stays however quiet it is.
const PROOF: Duration = Duration::from_secs(30);
/// Bonds the stack holds: the phone's, and a new phone's beside it until
/// the application saves the new one and the old one goes.
const BONDS: usize = 2;
/// A pairing runs on the phone's connection, from its confirm to its end:
/// the stack holds its bond before it reports the end, so the table is
/// not reconciled meanwhile.
static PAIRING: AtomicBool = AtomicBool::new(false);
/// The revision the phone last wrote back as fully synced, this link.
static ACKED: Mutex<RefCell<Option<u32>>> = Mutex::new(RefCell::new(None));
/// A channel of the phone's is open.
static CHANNEL_OPEN: AtomicBool = AtomicBool::new(false);
/// Channel memory in external RAM: an SDU (at least the channel MTU, which
/// the packet pool caps), one of the phone's sealed frames, a request head,
/// and body and response pieces.
const SDU: usize = 256;
const PIECE: usize = 512;
const CHANNEL_MEMORY: usize =
    SDU + exchange::FRAME_MAX + firmware_services::http::MAX_HEAD + PIECE + PIECE + SDU;
/// The peripheral role holds no advertiser and no connection.
static ROLE_QUIET: AtomicBool = AtomicBool::new(true);
static SCAN_REPORTS: AtomicU32 = AtomicU32::new(0);
/// Signal range of the current scan only; reset when each scan starts.
static SCAN_RSSI_MIN: AtomicI32 = AtomicI32::new(i32::MAX);
static SCAN_RSSI_MAX: AtomicI32 = AtomicI32::new(i32::MIN);
static TARGET: Mutex<RefCell<Option<Address>>> = Mutex::new(RefCell::new(None));
/// The chosen sensor's signal in its last advertisement this scan found;
/// `i32::MIN` until one does.
static TARGET_RSSI: AtomicI32 = AtomicI32::new(i32::MIN);

static STATE: Mutex<RefCell<Snapshot>> = Mutex::new(RefCell::new(Snapshot {
    link: Link::Off,
    connections: 0,
    disconnections: 0,
    notifications: 0,
    dropped: 0,
    scan_reports: 0,
}));

#[gatt_server(connections_max = 2)]
struct Server {
    sync: SyncService,
}

#[gatt_service(uuid = "56414e41-0001-4c69-6e6b-c606c606c606")]
struct SyncService {
    /// The L2CAP PSM the phone connects its byte stream to.
    #[characteristic(uuid = "56414e41-0002-4c69-6e6b-c606c606c606", read, permissions(authenticated), value = SYNC_PSM)]
    psm: u16,
    /// The application's sync revision (`exchange::revision`), little-endian:
    /// what the phone pulls last changed at it. A subscribed phone is told
    /// each new one, which is what wakes its app to sync.
    #[characteristic(
        uuid = "56414e41-0003-4c69-6e6b-c606c606c606",
        read,
        notify,
        permissions(authenticated),
        value = 0
    )]
    revision: u32,
    /// The revision the phone wrote back once a pass took everything it
    /// stood for, little-endian. Until it matches, the device tells the
    /// revision again every `REMIND` while no channel is open and no ride
    /// holds what the phone would pull.
    #[characteristic(
        uuid = "56414e41-0004-4c69-6e6b-c606c606c606",
        read,
        write,
        permissions(authenticated),
        value = 0
    )]
    ack: u32,
}

struct ScanCounter;

impl EventHandler for ScanCounter {
    fn on_adv_reports(&self, mut reports: LeAdvReportsIter<'_>) {
        while let Some(Ok(report)) = reports.next() {
            SCAN_REPORTS.fetch_add(1, Ordering::Relaxed);
            SCAN_RSSI_MIN.fetch_min(i32::from(report.rssi), Ordering::Relaxed);
            SCAN_RSSI_MAX.fetch_max(i32::from(report.rssi), Ordering::Relaxed);
            let name = AdStructure::decode(report.data)
                .find_map(|item| match item {
                    Ok(
                        AdStructure::CompleteLocalName(name)
                        | AdStructure::ShortenedLocalName(name),
                    ) => Text::new(name),
                    _ => None,
                })
                .unwrap_or(Text::empty());
            // BdAddr is always six bytes; the conversion cannot fail.
            if let Ok(address) = <[u8; 6]>::try_from(report.addr.raw()) {
                CONTROL.update_discoveries(|discoveries| {
                    let slot = discoveries
                        .iter()
                        .position(|item| item.is_some_and(|item| item.address == address))
                        .or_else(|| discoveries.iter().position(Option::is_none));
                    if let Some(slot) = slot {
                        discoveries[slot] = Some(Discovery {
                            name,
                            address,
                            random: report.addr_kind != AddrKind::PUBLIC,
                            rssi: report.rssi,
                        });
                    }
                });
            }
            let Some(selection) = critical_section::with(|cs| *SELECTION.borrow_ref(cs)) else {
                continue;
            };
            let name_matches = (selection.name.is_empty() && selection.address.is_some())
                || AdStructure::decode(report.data).any(|item| {
                    matches!(item,
                    Ok(AdStructure::CompleteLocalName(name) | AdStructure::ShortenedLocalName(name))
                    if name == selection.name.bytes())
                });
            let address_matches = selection
                .address
                .is_none_or(|address| report.addr.raw() == address.as_slice());
            if name_matches && address_matches {
                TARGET_RSSI.store(i32::from(report.rssi), Ordering::Relaxed);
                critical_section::with(|cs| {
                    *TARGET.borrow_ref_mut(cs) = Some(Address {
                        kind: report.addr_kind,
                        addr: report.addr,
                    });
                });
            }
        }
    }
}

/// The chosen sensor's signal at its last advertisement.
pub fn target_rssi() -> Option<i8> {
    let rssi = TARGET_RSSI.load(Ordering::Relaxed);
    (rssi != i32::MIN).then(|| rssi.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8)
}

pub fn snapshot() -> Snapshot {
    let mut state = critical_section::with(|cs| *STATE.borrow_ref(cs));
    state.scan_reports = SCAN_REPORTS.load(Ordering::Relaxed);
    state
}
fn update_state(update: impl FnOnce(&mut Snapshot)) {
    critical_section::with(|cs| update(&mut STATE.borrow_ref_mut(cs)));
}

fn set_link(link: Link) {
    update_state(|state| state.link = link);
}

fn disconnected() {
    update_state(|state| {
        state.link = Link::Retrying;
        state.disconnections = state.disconnections.saturating_add(1);
    });
}

#[embassy_executor::task]
pub async fn start(bt: BT<'static>) {
    let heap_before = esp_alloc::HEAP.free();
    let connector = match BleConnector::new(bt, Default::default()) {
        Ok(connector) => connector,
        Err(error) => {
            set_link(Link::Failed);
            exchange::set_link(PhoneLink::Failed);
            log::info!(target: "ble", "CYCLING_BLE init_failed error={:?}", error);
            return;
        }
    };
    let controller: BleController = ExternalController::new(connector);
    let mut resources: HostResources<
        BleController,
        DefaultPacketPool,
        CONNECTIONS,
        CHANNELS,
        1,
        BONDS,
    > = HostResources::new();
    // Read only: the eFuse is never written.
    let mac = esp_hal::efuse::interface_mac_address(esp_hal::efuse::InterfaceMacAddress::Bluetooth);
    let mut factory = [0; 6];
    factory.copy_from_slice(&mac.as_bytes()[..6]);
    let stack = trouble_host::new(controller, &mut resources)
        .set_random_address(Address::random(bonding::identity(factory)))
        .register_l2cap_spsm(SYNC_PSM)
        .set_io_capabilities(IoCapabilities::DisplayYesNo)
        .build();
    let central = stack.central();
    let peripheral = stack.peripheral();
    let mut runner = stack.runner();
    let server = match Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: "VANA",
        appearance: &appearance::computer::GENERIC_COMPUTER,
    })) {
        Ok(server) => server,
        Err(_) => {
            set_link(Link::Failed);
            exchange::set_link(PhoneLink::Failed);
            log::info!(target: "ble", "CYCLING_BLE server_failed");
            return;
        }
    };

    log::info!(target: "ble",
        "CYCLING_BLE ready mode={} att_mtu_max=60 heap_before={} heap_after={} psm_handle={}",
        "runtime",
        heap_before,
        esp_alloc::HEAP.free(),
        server.sync.psm.handle
    );

    CONTROL.with(|c| c.set_ready());
    let outcome = select3(
        runner.run_with_handler(&ScanCounter),
        application(&stack, central, peripheral, &server),
        peripheral_role(&stack, &server),
    )
    .await;
    CONTROL.with(|c| c.stop(ControlError::RunnerStopped));
    set_link(Link::Failed);
    exchange::set_link(PhoneLink::Failed);
    match outcome {
        Either3::First(Ok(())) => {
            log::info!(target: "ble", "CYCLING_BLE runner_stopped result=ok")
        }
        Either3::First(Err(_)) => {
            log::info!(target: "ble", "CYCLING_BLE runner_stopped result=error")
        }
        Either3::Second(()) | Either3::Third(()) => {
            log::info!(target: "ble", "CYCLING_BLE application_stopped")
        }
    }
}

/// Transport intent that survives individual operations and power cycles.
struct Session {
    retry: Reconnect,
}

/// Owner loop of the central role: power transitions first, then one command
/// or automatic reconnect, then a reconnect backoff or waiting for new work.
async fn application<'a>(
    stack: &'a BleStack<'_>,
    mut central: BleCentral<'a>,
    mut peripheral: BlePeripheral<'a>,
    server: &Server<'_>,
) {
    let mut session = Session {
        retry: Reconnect::default(),
    };
    loop {
        if !CONTROL.with(|c| c.ready()) {
            return;
        }
        if CONTROL.with(|c| c.suspended()) {
            // Re-check from the top after quiescing: a disconnect timeout can
            // stop the owner, and then nothing would ever signal it again.
            if CONTROL.with(|c| c.power()) == PeripheralState::Pending {
                quiesce(stack, &mut peripheral).await;
            } else {
                CONTROL.changed().await;
            }
            continue;
        }
        // Keep selection and reconnect intent unchanged across power
        // preparation. Fresh transport work resumes below.
        if CONTROL.with(|c| c.complete_resume()) == PeripheralState::Failed {
            CONTROL.changed().await;
            continue;
        }
        let requested = CONTROL.with(|c| c.take_command());
        let automatic = requested.is_none() && session.retry.requested();
        let operation = if automatic {
            Some(BleOperation::Connect)
        } else {
            requested
        };
        if let Some(operation) = operation {
            central = perform(operation, automatic, &mut session, stack, central, server).await;
        }
        if !CONTROL.with(|c| c.ready()) {
            return;
        }
        if CONTROL.with(|c| c.suspended()) {
            continue;
        }
        idle(&mut session).await;
    }
}

/// Stop scanning and advertising with the runner alive, and report whether the
/// controller acknowledged inactivity.
async fn quiesce(stack: &BleStack<'_>, peripheral: &mut BlePeripheral<'_>) {
    // The peripheral role sees the suspend and lets go of its link first.
    let parked = embassy_time::with_timeout(Duration::from_secs(6), async {
        while !ROLE_QUIET.load(Ordering::Relaxed) {
            Timer::after_millis(20).await;
        }
    })
    .await
    .is_ok();
    // Dropping an advertiser/scan session only queues cancellation.
    // Wait for actual controller acknowledgements with the runner alive.
    let result = embassy_time::with_timeout(Duration::from_secs(5), async {
        stack.command(LeSetScanEnable::new(false, false)).await?;
        stack.command(LeSetAdvEnable::new(false)).await
    })
    .await;
    let mut quiet = parked && matches!(result, Ok(Ok(_)));
    if !quiet {
        CONTROL.with(|c| c.mark_uncertain());
    }
    // A peer can connect just before the advertising disable. Drain
    // that accepted controller connection before claiming inactivity.
    while let Some(connection) = peripheral.try_accept() {
        connection.disconnect();
        quiet &= wait_disconnected(&connection).await;
    }
    while PACKETS.try_receive().is_ok() {}
    let state = CONTROL.with(|c| c.suspend_outcome(quiet));
    set_link(if state == PeripheralState::Quiescent {
        Link::Off
    } else {
        Link::Failed
    });
    CONTROL.with(|c| c.power_complete(true, state));
}

async fn perform<'a>(
    operation: BleOperation,
    automatic: bool,
    session: &mut Session,
    stack: &'a BleStack<'_>,
    central: BleCentral<'a>,
    server: &Server<'_>,
) -> BleCentral<'a> {
    match operation {
        BleOperation::Select(selection) => {
            session.retry.disconnect();
            critical_section::with(|cs| *SELECTION.borrow_ref_mut(cs) = selection);
            while PACKETS.try_receive().is_ok() {}
            critical_section::with(|cs| *BATTERY.borrow_ref_mut(cs) = None);
            set_link(Link::Off);
            CONTROL.with(|c| c.finish(automatic, None));
            central
        }
        BleOperation::Disconnect => {
            session.retry.disconnect();
            set_link(Link::Off);
            CONTROL.with(|c| c.finish(automatic, None));
            central
        }
        BleOperation::Scan => {
            session.retry.disconnect();
            CONTROL.clear_discoveries();
            let (central, _, success) = scan_target(central).await;
            set_link(Link::Off);
            CONTROL.with(|c| c.finish(automatic, (!success).then_some(ControlError::ScanFailed)));
            central
        }
        BleOperation::Connect => connect(automatic, session, stack, central, server).await,
    }
}

async fn connect<'a>(
    automatic: bool,
    session: &mut Session,
    stack: &'a BleStack<'_>,
    central: BleCentral<'a>,
    server: &Server<'_>,
) -> BleCentral<'a> {
    if !automatic {
        session.retry.connect();
    }
    let Some(selection) = critical_section::with(|cs| *SELECTION.borrow_ref(cs)) else {
        set_link(Link::Off);
        session.retry.disconnect();
        CONTROL.with(|c| c.finish(automatic, Some(ControlError::Unconfigured)));
        return central;
    };
    let (mut central, target, _) = scan_target(central).await;
    // A suspend, or a user command overriding an automatic retry, wins.
    if CONTROL.with(|c| c.suspended()) || (automatic && CONTROL.with(|c| c.has_command())) {
        return central;
    }
    let Some(target) = target else {
        set_link(Link::Failed);
        CONTROL.with(|c| c.finish(automatic, Some(ControlError::PeerNotFound)));
        return central;
    };
    set_link(Link::Connecting);
    let before = snapshot().connections;
    let result = client_attempt(stack, &mut central, server, target, selection, !automatic).await;
    if snapshot().connections != before {
        session.retry.recovered();
        disconnected();
    }
    match result {
        Ok(()) if CONTROL.with(|c| c.has_command()) => set_link(Link::Off),
        result => {
            set_link(Link::Failed);
            CONTROL.with(|c| {
                c.finish(
                    automatic,
                    Some(result.err().unwrap_or(ControlError::ConnectionEnded)),
                )
            });
        }
    }
    central
}

/// Between central operations: a reconnect backoff, or simply waiting for the
/// next command or power request.
async fn idle(session: &mut Session) {
    if session.retry.requested() {
        let _ = select(
            CONTROL.work_pending(),
            Timer::after_secs(session.retry.delay()),
        )
        .await;
    } else {
        CONTROL.work_pending().await;
    }
}

async fn scan_target<C>(
    central: Central<'_, C, DefaultPacketPool>,
) -> (Central<'_, C, DefaultPacketPool>, Option<Address>, bool)
where
    C: Controller + ControllerCmdSync<LeSetScanParams>,
{
    critical_section::with(|cs| *TARGET.borrow_ref_mut(cs) = None);
    set_link(Link::Scanning);
    let reports_before = SCAN_REPORTS.load(Ordering::Relaxed);
    SCAN_RSSI_MIN.store(i32::MAX, Ordering::Relaxed);
    SCAN_RSSI_MAX.store(i32::MIN, Ordering::Relaxed);
    TARGET_RSSI.store(i32::MIN, Ordering::Relaxed);
    let mut scanner = Scanner::new(central);
    let scan_config = ScanConfig {
        active: true,
        phys: PhySet::M1,
        interval: Duration::from_millis(100),
        window: Duration::from_millis(50),
        ..Default::default()
    };
    let success = match scanner.scan(&scan_config).await {
        Ok(session) => {
            let _ = select(Timer::after_secs(10), CONTROL.wait_until(|c| c.suspended())).await;
            drop(session);
            Timer::after_millis(100).await;
            true
        }
        Err(_) => false,
    };
    let target = critical_section::with(|cs| TARGET.borrow_ref_mut(cs).take());
    let reports = SCAN_REPORTS.load(Ordering::Relaxed);
    let observed = reports != reports_before;
    log::info!(target: "ble",
        "CYCLING_BLE scan_done found={} reports={} rssi_min={} rssi_max={}",
        target.is_some(),
        reports,
        if observed {
            SCAN_RSSI_MIN.load(Ordering::Relaxed)
        } else {
            0
        },
        if observed {
            SCAN_RSSI_MAX.load(Ordering::Relaxed)
        } else {
            0
        }
    );
    (scanner.into_inner(), target, success)
}

async fn client_attempt<'a, C>(
    stack: &'a Stack<'_, C, DefaultPacketPool>,
    central: &mut Central<'a, C, DefaultPacketPool>,
    server: &Server<'_>,
    target: Address,
    selection: Selection,
    report_completion: bool,
) -> Result<(), ControlError>
where
    C: Controller,
{
    let filter = [target];
    let connect_config = ConnectConfig {
        connect_params: Default::default(),
        scan_config: ScanConfig {
            filter_accept_list: &filter,
            timeout: Duration::from_secs(10),
            ..Default::default()
        },
    };
    let connection =
        embassy_time::with_timeout(Duration::from_secs(12), central.connect(&connect_config))
            .await
            .map_err(|_| {
                // Cancellation can race a controller connection-complete event.
                // The public host API cannot prove that late connection absent.
                CONTROL.with(|c| c.mark_uncertain());
                ControlError::ConnectTimeout
            })?
            .map_err(|_| ControlError::ConnectFailed)?;
    update_state(|state| state.connections = state.connections.saturating_add(1));
    log::info!(target: "ble", "CYCLING_BLE transport_connected");
    // Serve the peer too: it may be a GATT client of ours (BlueZ discovers
    // every LE peer) and drops the link when a request stays unanswered for
    // the 30 s ATT transaction timeout. This also observes the disconnect.
    let connection = connection
        .with_attribute_server(server)
        .map_err(|_| ControlError::GattFailed)?;
    let exchange = async {
        let client = embassy_time::with_timeout(
            Duration::from_secs(10),
            GattClient::<C, DefaultPacketPool, 12>::new(stack, connection.raw()),
        )
        .await
        .map_err(|_| ControlError::GattFailed)?
        .map_err(|_| ControlError::GattFailed)?;
        match select3(
            client.task(),
            data_protocol(&client, selection, report_completion),
            serve_peer(stack, &connection),
        )
        .await
        {
            Either3::First(_) => Err(ControlError::GattFailed),
            Either3::Second(result) => result.map_err(|_| ControlError::GattFailed),
            Either3::Third(error) => Err(error),
        }
    };
    let result = match select(exchange, CONTROL.work_pending()).await {
        Either::First(result) => result,
        Either::Second(()) => Ok(()),
    };
    connection.raw().disconnect();
    if !wait_disconnected(connection.raw()).await {
        return Err(ControlError::DisconnectTimeout);
    }
    result
}

/// Answer the peer's ATT requests and connection parameter requests until the
/// link ends. Returns only when the peer or controller ended the link.
async fn serve_peer<C>(
    stack: &Stack<'_, C, DefaultPacketPool>,
    connection: &GattConnection<'_, '_, DefaultPacketPool>,
) -> ControlError
where
    C: Controller,
{
    loop {
        match connection.next().await {
            GattConnectionEvent::Disconnected { reason } => {
                log::info!(target: "ble", "CYCLING_BLE link_lost reason={:?}", reason);
                return ControlError::LinkLost;
            }
            GattConnectionEvent::Gatt { event } => {
                if let Ok(reply) = event.accept() {
                    reply.send().await;
                }
            }
            GattConnectionEvent::RequestConnectionParams(request) => {
                let _ = request.accept(None, stack).await;
            }
            _ => {}
        }
    }
}

async fn data_protocol<C>(
    client: &GattClient<'_, C, DefaultPacketPool, 12>,
    selection: Selection,
    report_completion: bool,
) -> Result<(), ()>
where
    C: Controller,
{
    let services = embassy_time::with_timeout(
        Duration::from_secs(10),
        client.services_by_uuid(&Uuid::new_short(selection.service)),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    let service = services.first().cloned().ok_or(())?;
    let measurement: Characteristic<[u8]> = embassy_time::with_timeout(
        Duration::from_secs(10),
        client.characteristic_by_uuid(&service, &Uuid::new_short(selection.characteristic)),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    let mut subscription = embassy_time::with_timeout(
        Duration::from_secs(10),
        client.subscribe(&measurement, false),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    let mut battery = find_battery(client).await;
    let mut battery_due_ms = 0;
    set_link(Link::Connected);
    if report_completion {
        CONTROL.with(|c| c.complete(None));
    }
    loop {
        if let Some(characteristic) = &battery {
            let now = embassy_time::Instant::now().as_millis();
            if now >= battery_due_ms {
                battery_due_ms = now.saturating_add(BATTERY_REREAD_MS);
                if !read_battery(client, characteristic).await {
                    battery = None;
                }
            }
        }
        let Ok(notification) =
            embassy_time::with_timeout(Duration::from_secs(1), subscription.next()).await
        else {
            continue;
        };
        let now = embassy_time::Instant::now().as_millis();
        let data: &[u8] = notification.as_ref();
        update_state(|state| state.notifications = state.notifications.saturating_add(1));
        let state = snapshot();
        let mut packet = Packet {
            connection: state.connections,
            sequence: state.notifications,
            dropped: state.dropped,
            received_ms: now,
            bytes: [0; 60],
            length: data.len().min(60) as u8,
        };
        if data.len() > packet.bytes.len() {
            update_state(|state| state.dropped = state.dropped.saturating_add(1));
            continue;
        }
        packet.bytes[..data.len()].copy_from_slice(data);
        // One bounded consumer queue. A slow client cannot stall BLE acquisition;
        // sequence/drop stamps let it reject queued data from before a loss.
        if PACKETS.try_send(packet).is_err() {
            update_state(|state| state.dropped = state.dropped.saturating_add(1));
        }
    }
}

/// The peer's Battery Level characteristic, when it has one. Any failure means
/// no battery reading, never a failed connection.
async fn find_battery<C>(
    client: &GattClient<'_, C, DefaultPacketPool, 12>,
) -> Option<Characteristic<[u8]>>
where
    C: Controller,
{
    let services = embassy_time::with_timeout(
        BATTERY_STEP,
        client.services_by_uuid(&Uuid::new_short(BATTERY_SERVICE)),
    )
    .await
    .ok()?
    .ok()?;
    let service = services.first()?.clone();
    embassy_time::with_timeout(
        BATTERY_STEP,
        client.characteristic_by_uuid(&service, &Uuid::new_short(BATTERY_LEVEL)),
    )
    .await
    .ok()?
    .ok()
}

/// Read the level once. Returns false after a timeout: trouble-host's
/// `request` is not cancel-safe, so a timed-out read leaves its reply queued
/// and the next request on this connection would take that stale reply for its
/// own. No request of any kind may follow a timed-out one, so the caller stops
/// reading for the rest of the connection; a new connection starts clean.
async fn read_battery<C>(
    client: &GattClient<'_, C, DefaultPacketPool, 12>,
    characteristic: &Characteristic<[u8]>,
) -> bool
where
    C: Controller,
{
    let mut value = [0u8; 4];
    let read = embassy_time::with_timeout(
        BATTERY_STEP,
        client.read_characteristic(characteristic, &mut value),
    )
    .await;
    let Ok(Ok(1)) = read else {
        return read.is_ok();
    };
    let level = BatteryLevel {
        connection: snapshot().connections,
        raw: value[0],
        received_ms: embassy_time::Instant::now().as_millis(),
    };
    critical_section::with(|cs| *BATTERY.borrow_ref_mut(cs) = Some(level));
    true
}

/// The pairing the phone link is wanted for: the device holds one and the
/// radio is ready and not suspended. Where the application takes requests
/// from does not matter: the link stays while it serves Wi-Fi or a ride.
fn wanted() -> Option<Pairing> {
    exchange::pairing().filter(|_| CONTROL.with(|c| c.ready() && !c.suspended()))
}

/// Returns once the phone link is no longer wanted for `pairing`.
async fn unwanted(pairing: Pairing) {
    while wanted() == Some(pairing) {
        Timer::after_millis(200).await;
    }
}

/// The application's sync revision once it differs from `published`.
async fn revised(published: Option<u32>) -> u32 {
    loop {
        if let Some(revision) = exchange::revision().filter(|r| Some(*r) != published) {
            return revision;
        }
        Timer::after_millis(200).await;
    }
}

/// Returns `REMIND` from now, or once `published` moves, whichever is first,
/// when the phone has not acknowledged `published`, holds no channel and no
/// ride holds what it would pull: a locked phone's app ran out of time
/// before its pass ended, and the next notification wakes it to go on.
/// During a ride only the status answers, so the saved ride's revision is
/// the next thing told.
async fn unacknowledged(published: Option<u32>) {
    loop {
        Timer::after(REMIND).await;
        let acked = critical_section::with(|cs| *ACKED.borrow_ref(cs));
        if published.is_some()
            && acked != published
            && !CHANNEL_OPEN.load(Ordering::Relaxed)
            && !exchange::riding()
        {
            return;
        }
    }
}

/// Owner loop of the peripheral role, beside the central's: advertise and
/// hold the phone's link while it is wanted.
async fn peripheral_role(stack: &BleStack<'_>, server: &Server<'_>) {
    let mut peripheral = stack.peripheral();
    exchange::install(
        || crate::drivers::psram::zeroed(exchange::BUFFER),
        || crate::drivers::psram::zeroed(exchange::INBOX),
    );
    let mut memory = crate::drivers::psram::zeroed(CHANNEL_MEMORY);
    exchange::salt_revision(esp_hal::rng::Rng::new().random());
    // Boot, and each disconnect, start the fast advertising.
    let mut fast_until = Instant::now() + FAST_ADVERTISING;
    loop {
        sync_phone(stack);
        let Some(pairing) = wanted() else {
            exchange::set_link(PhoneLink::Off);
            ROLE_QUIET.store(true, Ordering::Relaxed);
            Timer::after_millis(200).await;
            continue;
        };
        ROLE_QUIET.store(false, Ordering::Relaxed);
        let result = match memory.as_deref_mut() {
            Some(memory) => {
                phone_link(
                    stack,
                    &mut peripheral,
                    server,
                    memory,
                    pairing,
                    &mut fast_until,
                )
                .await
            }
            None => {
                log::warn!(target: "ble", "CYCLING_BLE phone no external RAM for the channel");
                exchange::set_link(PhoneLink::Failed);
                unwanted(pairing).await;
                Ok(())
            }
        };
        if result.is_err() {
            // A GATT error can drop a live connection and only queue its
            // disconnect. Do not claim power quiescence without completion.
            CONTROL.with(|c| c.mark_uncertain());
            Timer::after_secs(1).await;
        }
    }
}

/// Advertise the sync service as `VANA` with the pairing's id, quickly
/// until `fast_until` and slowly after, then hold one phone's connection
/// and serve its channels until the link ends or the phone link is
/// unwanted for `pairing`. Only the supervision timeout, the phone, a new
/// pairing, a suspended radio or a central that proves no key within
/// `PROOF` end it: silence is its normal state.
async fn phone_link<'a>(
    stack: &'a BleStack<'_>,
    peripheral: &mut BlePeripheral<'a>,
    server: &Server<'_>,
    memory: &mut [u8],
    pairing: Pairing,
    fast_until: &mut Instant,
) -> Result<(), ()> {
    let mut adv_data = [0; 31];
    let adv_len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::IncompleteServiceUuids128(&[SYNC_SERVICE_LE]),
        ],
        &mut adv_data,
    )
    .map_err(drop)?;
    // Service data for a 128-bit UUID: the sync service, then the id.
    let mut service_data = [0; 20];
    service_data[..16].copy_from_slice(&SYNC_SERVICE_LE);
    service_data[16..].copy_from_slice(&pairing.id);
    let mut scan_data = [0; 31];
    let scan_len = AdStructure::encode_slice(
        &[
            AdStructure::CompleteLocalName(PHONE_NAME),
            AdStructure::Unknown {
                ty: 0x21,
                data: &service_data,
            },
        ],
        &mut scan_data,
    )
    .map_err(drop)?;
    let fast = Instant::now() < *fast_until;
    let interval = if fast { FAST_INTERVAL } else { PHONE_INTERVAL };
    let parameters = AdvertisementParameters {
        interval_min: interval,
        interval_max: interval,
        ..Default::default()
    };
    let advertiser = peripheral
        .advertise(
            &parameters,
            Advertisement::ConnectableScannableUndirected {
                adv_data: &adv_data[..adv_len],
                scan_data: &scan_data[..scan_len],
            },
        )
        .await
        .map_err(drop)?;
    exchange::set_link(PhoneLink::Advertising);
    log::info!(target: "ble", "CYCLING_BLE phone_advertising fast={}", fast);
    let slow_down = async {
        if fast {
            Timer::at(*fast_until).await
        } else {
            core::future::pending().await
        }
    };
    let connection = match select3(advertiser.accept(), unwanted(pairing), slow_down).await {
        Either3::First(result) => {
            let connection = result.map_err(drop)?;
            connection.set_bondable(true).map_err(drop)?;
            connection.with_attribute_server(server).map_err(drop)?
        }
        // Unwanted, or time to advertise slowly: the next call does.
        Either3::Second(()) | Either3::Third(()) => return Ok(()),
    };
    // Connected once the phone's first frame opens under the key
    // (`exchange::serve_channel`): a phone without it never is, and is let
    // go at the deadline.
    let deadline = Instant::now() + PROOF;
    // What the phone reads before it subscribes; a notification carries
    // each later one.
    let mut published = exchange::revision();
    log::info!(target: "ble",
        "CYCLING_BLE phone_connected heap_free={} revision={:?} riding={}",
        esp_alloc::HEAP.free(), published, exchange::riding()
    );
    critical_section::with(|cs| *ACKED.borrow_ref_mut(cs) = None);
    let _ = server.set(&server.sync.ack, &0);
    open_link(stack, connection.raw()).await;
    let listener = L2capChannel::listen(stack, connection.raw());
    // One future for the channels' whole life, polled beside the GATT loop
    // and never restarted: dropping it mid-send would cut a response short.
    let mut sync = core::pin::pin!(serve_sync(stack, &listener, memory, &pairing));
    if let Some(revision) = published {
        let _ = server.set(&server.sync.revision, &revision);
    }
    let ended = loop {
        let tell = async { select(revised(published), unacknowledged(published)).await };
        let leave = select3(
            unwanted(pairing),
            exchange::unproven(deadline),
            bond_removed(stack),
        );
        match select4(connection.next(), leave, sync.as_mut(), tell).await {
            Either4::Fourth(moved) => {
                let (revision, why) = match moved {
                    Either::First(revision) => (revision, "moved"),
                    Either::Second(()) => (published.unwrap_or_default(), "unacked"),
                };
                published = Some(revision);
                let told = embassy_time::with_timeout(
                    Duration::from_secs(2),
                    server.sync.revision.notify(&connection, &revision, true),
                )
                .await;
                log::info!(target: "ble",
                    "CYCLING_BLE sync_revision value={} why={} notified={}",
                    revision, why, matches!(told, Ok(Ok(())))
                );
            }
            Either4::First(GattConnectionEvent::Disconnected { reason }) => {
                log::info!(target: "ble", "CYCLING_BLE phone_disconnected reason={:?}", reason);
                break true;
            }
            Either4::First(GattConnectionEvent::Gatt { event }) => {
                let ack = match &event {
                    GattEvent::Write(write) => write.handle() == server.sync.ack.handle,
                    _ => false,
                };
                if let Ok(reply) = event.accept() {
                    reply.send().await;
                }
                if ack && let Ok(acked) = server.get(&server.sync.ack) {
                    critical_section::with(|cs| *ACKED.borrow_ref_mut(cs) = Some(acked));
                    log::info!(target: "ble", "CYCLING_BLE sync_acked value={}", acked);
                }
            }
            Either4::First(GattConnectionEvent::RequestConnectionParams(request)) => {
                let _ = request.accept(None, stack).await;
            }
            Either4::First(GattConnectionEvent::PassKeyConfirm(key)) => {
                let pairable = exchange::phone().pairable;
                let event = bonding::Event::Confirm {
                    digits: key.value(),
                };
                let accepted = match bonding::decide(pairable, event) {
                    bonding::Action::Accept { digits } => {
                        PAIRING.store(true, Ordering::Relaxed);
                        exchange::set_link(PhoneLink::Confirming { digits });
                        connection.raw().pass_key_confirm().is_ok()
                    }
                    _ => {
                        let _ = connection.raw().pass_key_cancel();
                        false
                    }
                };
                log::info!(target: "ble",
                    "CYCLING_BLE phone_confirm digits={:06} pairable={} accepted={}",
                    key.value(), pairable, accepted
                );
            }
            Either4::First(GattConnectionEvent::PairingComplete {
                security_level,
                bond,
            }) => {
                let event = bonding::Event::Complete {
                    authenticated: security_level.authenticated(),
                    bond: bond.as_ref().map(encode_bond),
                };
                let published = match bonding::decide(exchange::phone().pairable, event) {
                    bonding::Action::Publish(bond) => {
                        exchange::publish_bond(bond);
                        true
                    }
                    _ => false,
                };
                PAIRING.store(false, Ordering::Relaxed);
                exchange::set_link(PhoneLink::Advertising);
                log::info!(target: "ble",
                    "CYCLING_BLE phone_paired level={:?} bonded={} published={}",
                    security_level, bond.is_some(), published
                );
            }
            Either4::First(GattConnectionEvent::PairingFailed(error)) => {
                PAIRING.store(false, Ordering::Relaxed);
                exchange::set_link(PhoneLink::Advertising);
                log::info!(target: "ble", "CYCLING_BLE phone_pairing_failed error={:?}", error);
            }
            Either4::First(GattConnectionEvent::Encrypted {
                security_level,
                bond,
            }) => {
                // Only the bonded phone authenticates: it holds the link,
                // and it hears the revision whatever it wrote before.
                let subscribed = security_level.authenticated() && {
                    exchange::set_link(PhoneLink::Connected);
                    subscribe_revision(server, connection.raw())
                };
                log::info!(target: "ble",
                    "CYCLING_BLE phone_encrypted level={:?} stored_bond={} subscribed={}",
                    security_level, bond.is_some(), subscribed
                );
            }
            Either4::First(_) => {}
            // The bond this link was made with is gone.
            Either4::Second(Either3::Third(())) => {
                log::info!(target: "ble", "CYCLING_BLE phone_bond_removed");
                connection.raw().disconnect();
                wait_disconnected(connection.raw()).await;
                break true;
            }
            // A new pairing, or the radio suspends: let the phone go.
            Either4::Second(Either3::First(())) => {
                connection.raw().disconnect();
                wait_disconnected(connection.raw()).await;
                break false;
            }
            // No key proved in time: free the link for the paired phone.
            Either4::Second(Either3::Second(())) => {
                log::info!(target: "ble", "CYCLING_BLE phone_unproven after_s={}", PROOF.as_secs());
                connection.raw().disconnect();
                wait_disconnected(connection.raw()).await;
                break true;
            }
            Either4::Third(never) => match never {},
        }
    };
    exchange::set_link(PhoneLink::Off);
    PAIRING.store(false, Ordering::Relaxed);
    CHANNEL_OPEN.store(false, Ordering::Relaxed);
    if ended {
        *fast_until = Instant::now() + FAST_ADVERTISING;
    }
    Ok(())
}

/// Subscribe the bonded phone to the revision's notifications. A bonded
/// client's subscription outlives its links, but the stack keeps it in RAM
/// only and the bond holds none, so after a reboot the phone, which never
/// writes it again by itself, would not hear a ride end. False when the
/// server has no table for the connection.
fn subscribe_revision(server: &Server<'_>, connection: &Connection<'_, DefaultPacketPool>) -> bool {
    let Some(cccd) = server.sync.revision.cccd_handle else {
        return false;
    };
    let Some(mut table) = server.get_client_att_table(connection) else {
        return false;
    };
    let notify = 1u16.to_le_bytes();
    if table.write(cccd, 0, &notify).is_err() {
        return false;
    }
    server.set_client_att_table(connection, &table.view());
    true
}

/// The bond's bytes: identity address kind and address, IRK, LTK, level.
fn encode_bond(bond: &BondInformation) -> Bond {
    let mut bytes = [0; Bond::BYTES];
    let identity = bond.identity;
    bytes[0] = u8::from(identity.addr.kind == AddrKind::RANDOM);
    bytes[1..7].copy_from_slice(identity.addr.addr.raw());
    if let Some(irk) = identity.irk {
        bytes[7] = 1;
        bytes[8..24].copy_from_slice(&irk.0.get().to_le_bytes());
    }
    bytes[24..40].copy_from_slice(&bond.ltk.0.to_le_bytes());
    bytes[40] = match bond.security_level {
        SecurityLevel::NoEncryption => 0,
        SecurityLevel::Encrypted => 1,
        SecurityLevel::EncryptedAuthenticated => 2,
    };
    Bond(bytes)
}

fn decode_bond(bond: &Bond) -> BondInformation {
    let bytes = &bond.0;
    let mut addr = [0; 6];
    addr.copy_from_slice(&bytes[1..7]);
    let irk = (bytes[7] == 1)
        .then(|| {
            let mut key = [0; 16];
            key.copy_from_slice(&bytes[8..24]);
            core::num::NonZeroU128::new(u128::from_le_bytes(key))
        })
        .flatten()
        .map(IdentityResolvingKey);
    let mut ltk = [0; 16];
    ltk.copy_from_slice(&bytes[24..40]);
    BondInformation {
        ltk: LongTermKey(u128::from_le_bytes(ltk)),
        identity: Identity {
            addr: Address {
                kind: if bytes[0] == 1 {
                    AddrKind::RANDOM
                } else {
                    AddrKind::PUBLIC
                },
                addr: BdAddr::new(addr),
            },
            irk,
        },
        is_bonded: true,
        security_level: match bytes[40] {
            2 => SecurityLevel::EncryptedAuthenticated,
            1 => SecurityLevel::Encrypted,
            _ => SecurityLevel::NoEncryption,
        },
    }
}

/// Follow the application's phone: open or close the pairing window, and
/// make the stack's bond table hold exactly its bond (none while a pairing
/// runs). True when a bond was removed.
fn sync_phone(stack: &BleStack<'_>) -> bool {
    let phone = exchange::phone();
    stack.set_pairable(phone.pairable);
    if PAIRING.load(Ordering::Relaxed) {
        return false;
    }
    let plan = stack.with_bond_information(|table| {
        let mut bonds: heapless::Vec<Bond, BONDS> = heapless::Vec::new();
        for bond in table {
            let _ = bonds.push(encode_bond(bond));
        }
        bonding::reconcile(bonds, phone.bond)
    });
    for bond in &plan.remove {
        let removed = stack
            .remove_bond_information(decode_bond(bond).identity)
            .is_ok();
        log::info!(target: "ble", "CYCLING_BLE bond_removed ok={}", removed);
    }
    if let Some(bond) = plan.add {
        let added = stack.add_bond_information(decode_bond(&bond)).is_ok();
        log::info!(target: "ble", "CYCLING_BLE bond_loaded ok={}", added);
    }
    !plan.remove.is_empty()
}

/// Follows the application's phone while a link is up; returns once a
/// bond was removed, so its peer is let go.
async fn bond_removed(stack: &BleStack<'_>) {
    while !sync_phone(stack) {
        Timer::after_millis(200).await;
    }
}

/// Link settings an iPhone grants (Apple's accessory guidelines): idle
/// costs a connection event every 300 ms that the device may skip four
/// times; a channel gets the 15 ms floor. Both supervise for 6 s.
const IDLE_LINK: RequestedConnParams = RequestedConnParams {
    min_connection_interval: Duration::from_millis(300),
    max_connection_interval: Duration::from_millis(315),
    max_latency: 4,
    min_event_length: Duration::from_millis(0),
    max_event_length: Duration::from_millis(0),
    supervision_timeout: Duration::from_secs(6),
};
const BUSY_LINK: RequestedConnParams = RequestedConnParams {
    min_connection_interval: Duration::from_millis(15),
    max_connection_interval: Duration::from_millis(15),
    max_latency: 0,
    min_event_length: Duration::from_millis(0),
    max_event_length: Duration::from_millis(15),
    supervision_timeout: Duration::from_secs(6),
};

/// A new link: 2M PHY and 251-byte packets for the channels to come. It
/// keeps the phone's interval until `serve_sync` paces it: a phone opens a
/// channel soon after it connects, and two pace requests at once collide.
/// Each is a request; log the outcome.
async fn open_link(stack: &BleStack<'_>, connection: &Connection<'_, DefaultPacketPool>) {
    let phy = connection.set_phy(stack, PhyKind::Le2M).await.is_ok();
    let length = connection
        .update_data_length(stack, 251, 2120)
        .await
        .is_ok();
    log::info!(target: "ble", "CYCLING_BLE open_link phy_req={} dle_req={}", phy, length);
}

/// Ask for `params`, once more a second later if the controller refused:
/// a procedure the phone started may still be running.
async fn pace_link(
    stack: &BleStack<'_>,
    connection: &Connection<'_, DefaultPacketPool>,
    params: &RequestedConnParams,
    name: &str,
) {
    for attempt in 1..=2 {
        let asked = embassy_time::with_timeout(
            Duration::from_secs(2),
            connection.update_connection_params(stack, params),
        )
        .await;
        let requested = matches!(asked, Ok(Ok(())));
        log::info!(target: "ble",
            "CYCLING_BLE link_pace {} requested={} attempt={}", name, requested, attempt
        );
        if requested {
            return;
        }
        Timer::after_secs(1).await;
    }
}

/// A link that opened no channel by then idles until one does.
const FIRST_CHANNEL: Duration = Duration::from_secs(5);

struct Incoming<'a, 's> {
    reader: L2capChannelReader<'a, DefaultPacketPool>,
    stack: &'a BleStack<'s>,
}

impl exchange::ReceiveSdu for Incoming<'_, '_> {
    async fn receive(&mut self, sdu: &mut [u8]) -> Option<usize> {
        self.reader.receive(self.stack, sdu).await.ok()
    }
}

struct Outgoing<'a, 's> {
    writer: L2capChannelWriter<'a, DefaultPacketPool>,
    stack: &'a BleStack<'s>,
}

impl exchange::SendSdu for Outgoing<'_, '_> {
    async fn send(&mut self, sdu: &[u8]) -> bool {
        self.writer.send(self.stack, sdu).await.is_ok()
    }
}

/// Accept the phone's channels on this connection and serve each through
/// the exchange, for the connection's life. A channel lasts until the phone
/// closes it, a new one replaces it (the phone opens one only after it gave
/// up the last), the link drops, or a frame waits `STALL` to go. The link
/// runs at the channel's pace while one is open and idles between them.
async fn serve_sync<'a>(
    stack: &'a BleStack<'_>,
    listener: &L2capChannelListener<'a, BleController, DefaultPacketPool>,
    memory: &mut [u8],
    pairing: &Pairing,
) -> core::convert::Infallible {
    let connection = listener.connection();
    let mut replacing = None;
    if embassy_time::with_timeout(FIRST_CHANNEL, listener.next())
        .await
        .map(|next| replacing = next.ok())
        .is_err()
    {
        pace_link(stack, connection, &IDLE_LINK, "idle").await;
    }
    loop {
        let pending = match replacing.take() {
            Some(pending) => pending,
            None => match listener.next().await {
                Ok(pending) => pending,
                Err(_) => {
                    log::info!(target: "ble", "CYCLING_BLE sync_accept_failed");
                    Timer::after_secs(1).await;
                    continue;
                }
            },
        };
        let authenticated = connection
            .security_level()
            .is_ok_and(|level| level.authenticated());
        if !authenticated {
            log::info!(target: "ble", "CYCLING_BLE sync_refused unauthenticated");
            let _ = pending
                .reject(stack, LeCreditConnResultCode::InsufficientAuthentication)
                .await;
            continue;
        }
        let channel = match pending.accept(stack, &L2capChannelConfig::default()).await {
            Ok(channel) => channel,
            Err(_) => {
                log::info!(target: "ble", "CYCLING_BLE sync_accept_failed");
                Timer::after_secs(1).await;
                continue;
            }
        };
        CHANNEL_OPEN.store(true, Ordering::Relaxed);
        pace_link(stack, connection, &BUSY_LINK, "busy").await;
        // `send` refuses an SDU over the peer's MTU; the cap at our own MTU as
        // well is the size the device runs were measured with.
        let piece = usize::from(channel.mtu().min(channel.peer_mtu()));
        log::info!(target: "ble",
            "CYCLING_BLE sync_open mtu={} mps={} peer_mtu={} peer_mps={}",
            channel.mtu(), channel.mps(), channel.peer_mtu(), channel.peer_mps()
        );
        let (writer, reader) = channel.split();
        let (sdu, rest) = memory.split_at_mut(SDU);
        let (frame, rest) = rest.split_at_mut(exchange::FRAME_MAX);
        let (head, rest) = rest.split_at_mut(firmware_services::http::MAX_HEAD);
        let (into, out) = rest.split_at_mut(PIECE);
        let rng = esp_hal::rng::Rng::new();
        let mut hello = [0; crate::drivers::seal::HELLO];
        for word in hello.chunks_mut(4) {
            word.copy_from_slice(&rng.random().to_le_bytes());
        }
        let mut serve = core::pin::pin!(exchange::serve_channel(
            Incoming { reader, stack },
            Outgoing { writer, stack },
            piece,
            exchange::ChannelBuffers {
                sdu,
                frame,
                head,
                into,
                out,
            },
            pairing,
            hello,
            STALL,
        ));
        let ended = match select(serve.as_mut(), listener.next()).await {
            Either::First(ended) => ended,
            Either::Second(Ok(next)) => {
                log::info!(target: "ble", "CYCLING_BLE sync_replaced");
                replacing = Some(next);
                continue;
            }
            Either::Second(Err(_)) => serve.await,
        };
        log::info!(target: "ble", "CYCLING_BLE sync_closed ended={:?}", ended);
        CHANNEL_OPEN.store(false, Ordering::Relaxed);
        pace_link(stack, connection, &IDLE_LINK, "idle").await;
    }
}

pub fn availability() -> Availability {
    match snapshot().link {
        Link::Failed => Availability::Failed,
        _ => Availability::Ready,
    }
}

/// Wait for a disconnect the host only queued. A timeout means the controller
/// may still hold the link: stop serving requests and fail closed.
async fn wait_disconnected(connection: &Connection<'_, DefaultPacketPool>) -> bool {
    if embassy_time::with_timeout(Duration::from_secs(5), async {
        while connection.is_connected() {
            Timer::after_millis(20).await;
        }
    })
    .await
    .is_err()
    {
        CONTROL.with(|c| c.mark_uncertain());
        set_link(Link::Failed);
        CONTROL.with(|c| c.stop(ControlError::DisconnectTimeout));
        false
    } else {
        true
    }
}
