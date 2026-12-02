//! Wi-Fi station with bounded recovery and a public HTTP connectivity check,
//! and a soft access point for the phone companion that takes the radio from
//! the station while it is up.
use core::sync::atomic::AtomicBool;
use core::sync::atomic::AtomicI32;
use core::sync::atomic::AtomicU8;
use core::sync::atomic::AtomicU32;
use core::sync::atomic::Ordering;
use embassy_executor::Spawner;
use embassy_futures::join::join;
use embassy_futures::select::Either;
use embassy_futures::select::Either3;
use embassy_futures::select::select;
use embassy_futures::select::select3;
use embassy_net::Runner;
use embassy_net::Stack;
use embassy_net::StackResources;
use embassy_net::dns::DnsQueryType;
use embassy_net::tcp::TcpSocket;
use embassy_net::udp::PacketMetadata;
use embassy_net::udp::UdpSocket;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::watch::Watch;
use embassy_time::Duration;
use embassy_time::Instant;
use embassy_time::Timer;
use embassy_time::with_timeout;
use esp_hal::peripherals::WIFI;
use esp_hal::rng::Rng;
use esp_radio::wifi::AuthenticationMethod;
use esp_radio::wifi::AuthenticationMethodConfig;
use esp_radio::wifi::Config;
use esp_radio::wifi::ConnectionError;
use esp_radio::wifi::ControllerConfig;
use esp_radio::wifi::DisconnectReason;
use esp_radio::wifi::Interface;
use esp_radio::wifi::Password;
use esp_radio::wifi::Ssid;
use esp_radio::wifi::WifiController;
use esp_radio::wifi::ap::AccessPointConfig as RadioAccessPoint;
use esp_radio::wifi::scan::ScanConfig;
use esp_radio::wifi::sta::StationConfig;
use firmware_services::connectivity::Reconnect;
use firmware_services::network_time::ParseError;
use firmware_services::network_time::Timestamp;

use crate::drivers::radio_control::DISCOVERIES;
use crate::drivers::radio_control::Shared;
use core::cell::RefCell;
use critical_section::Mutex;
use device_api::connectivity::ControlError;
use device_api::connectivity::ControlStatus;
use device_api::connectivity::NetworkDiscovery;
use device_api::connectivity::Text;
use device_api::connectivity::WifiConfig;
use device_api::connectivity::WifiOperation;
use device_api::connectivity::WifiState;
use device_api::connectivity::WifiStats;
use device_api::observation::Error;
use device_api::power::PeripheralState;

/// Power, command admission and discoveries. Public driver APIs cannot cancel
/// an in-flight scan or association after a timeout, so those mark it
/// uncertain for the rest of the boot; see `radio_control`.
static CONTROL: Shared<WifiOperation, NetworkDiscovery> = Shared::new();

pub fn power_status() -> PeripheralState {
    CONTROL.with(|c| c.power())
}
fn suspended() -> bool {
    CONTROL.with(|c| c.suspended())
}
pub fn power_request(suspend: bool) -> Result<(), Error> {
    CONTROL.power_request(suspend, || {
        RECOVERY_REQUESTED.store(false, Ordering::Release);
        GENERATION.fetch_add(1, Ordering::AcqRel);
    })
}
pub fn control() -> ControlStatus {
    CONTROL.with(|c| c.status())
}
pub fn discoveries() -> [Option<NetworkDiscovery>; DISCOVERIES] {
    CONTROL.discoveries()
}
pub fn request(operation: WifiOperation) -> Result<(), Error> {
    let _access = crate::capabilities::power::ACCESS.enter()?;
    CONTROL.request(operation)
}

static CONFIGURATION: Mutex<RefCell<Option<WifiConfig>>> = Mutex::new(RefCell::new(None));

/// Station association as seen by the connection owner.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Link {
    Unconfigured,
    Connecting,
    Associated,
    Retrying,
    Failed,
}
impl Link {
    fn load() -> Self {
        match LINK.load(Ordering::Relaxed) {
            0 => Self::Unconfigured,
            1 => Self::Connecting,
            2 => Self::Associated,
            3 => Self::Retrying,
            _ => Self::Failed,
        }
    }
    fn store(self) {
        LINK.store(self as u8, Ordering::Relaxed);
    }
}

/// DHCP and connectivity-check progress on the current association.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Probe {
    Waiting,
    Ready,
    Verified,
    Failed,
}
impl Probe {
    fn load() -> Self {
        match PROBE.load(Ordering::Relaxed) {
            0 => Self::Waiting,
            1 => Self::Ready,
            2 => Self::Verified,
            _ => Self::Failed,
        }
    }
    fn store(self) {
        PROBE.store(self as u8, Ordering::Relaxed);
    }
}

static LINK: AtomicU8 = AtomicU8::new(Link::Unconfigured as u8);
static PROBE: AtomicU8 = AtomicU8::new(Probe::Waiting as u8);
static RECOVERY_REQUESTED: AtomicBool = AtomicBool::new(false);
static RECOVERY_GENERATION: AtomicU32 = AtomicU32::new(0);
static FAULT: AtomicU8 = AtomicU8::new(0);
static GENERATION: AtomicU32 = AtomicU32::new(0);
static ASSOCIATIONS: AtomicU32 = AtomicU32::new(0);
static PROBE_SUCCESSES: AtomicU32 = AtomicU32::new(0);
static PROBE_FAILURES: AtomicU32 = AtomicU32::new(0);
/// Embassy-net keeps one waker per stack for its configuration, and two tasks
/// waiting on the stack take it from each other in a busy loop. Holds at most
/// `CONFIG_WAITERS` simultaneous waits; one more panics.
const CONFIG_WAITERS: usize = 4;
static STATION_CONFIG: Watch<CriticalSectionRawMutex, (), CONFIG_WAITERS> = Watch::new_with(());

async fn config_up(stack: Stack<'static>) {
    let mut changes = STATION_CONFIG
        .receiver()
        .expect("CONFIG_WAITERS covers every simultaneous wait");
    changes.get_and(|_| stack.is_config_up()).await;
}

/// The station's IPv4 address, big-endian, while its configuration is up;
/// zero, never a station's address, while it is down. Only `network`
/// writes it.
static STATION_ADDRESS: AtomicU32 = AtomicU32::new(0);

fn publish_address(stack: Stack<'static>) {
    let address = stack
        .config_v4()
        .map_or(0, |config| u32::from_be_bytes(config.address.address().octets()));
    STATION_ADDRESS.store(address, Ordering::Release);
}

/// The station's IPv4 address while its configuration is up.
pub fn station_address() -> Option<[u8; 4]> {
    match STATION_ADDRESS.load(Ordering::Acquire) {
        0 => None,
        address => Some(address.to_be_bytes()),
    }
}

async fn config_down(stack: Stack<'static>) {
    let mut changes = STATION_CONFIG
        .receiver()
        .expect("CONFIG_WAITERS covers every simultaneous wait");
    changes.get_and(|_| !stack.is_config_up()).await;
}

/// The associated station's signal in dBm, read this often by the
/// connection owner; `i32::MIN` until it has read one.
static RSSI: AtomicI32 = AtomicI32::new(i32::MIN);
const RSSI_EVERY: Duration = Duration::from_secs(5);
/// DHCP, DNS, the connectivity probe and SNTP, the two phone server
/// listeners and one spare. Both sets live in PSRAM, so room costs no
/// internal RAM.
const RESOURCES: StackResources<7> = StackResources::new();
/// Embassy's DNS socket, the access point's DHCP server and the two phone
/// server listeners.
const AP_RESOURCES: StackResources<4> = StackResources::new();
/// The access point's own address; its DHCP server hands out the rest of the /24.
pub const AP_ADDRESS: [u8; 4] = [192, 168, 4, 1];

/// A pending access point request, taken by the connection owner.
#[derive(Clone, Copy)]
enum ApCommand {
    Start(device_api::server::AccessPointConfig),
    Stop,
}
static AP_COMMAND: Mutex<RefCell<Option<ApCommand>>> = Mutex::new(RefCell::new(None));
static AP_STATE: AtomicU8 = AtomicU8::new(0);
/// Stations holding a DHCP lease, as the access point's DHCP server counts them.
pub static AP_CLIENTS: AtomicU8 = AtomicU8::new(0);

fn ap_store(state: device_api::server::AccessPointState) {
    use device_api::server::AccessPointState as S;
    AP_STATE.store(
        match state {
            S::Off | S::Unsupported => 0,
            S::Starting => 1,
            S::Up { .. } => 2,
            S::Stopping => 3,
            S::Failed => 4,
        },
        Ordering::Release,
    );
}

pub fn access_point_state() -> device_api::server::AccessPointState {
    use device_api::server::AccessPointState as S;
    match AP_STATE.load(Ordering::Acquire) {
        0 => S::Off,
        1 => S::Starting,
        2 => S::Up {
            clients: AP_CLIENTS.load(Ordering::Relaxed),
        },
        3 => S::Stopping,
        _ => S::Failed,
    }
}

/// Ask the connection owner to start or stop the access point.
pub fn access_point_request(
    start: Option<device_api::server::AccessPointConfig>,
) -> Result<(), Error> {
    if start.is_some() && (suspended() || CONTROL.with(|c| c.power()) != PeripheralState::Running) {
        return Err(Error::Unavailable);
    }
    if access_point_state() == device_api::server::AccessPointState::Failed {
        return Err(Error::Failed);
    }
    let command = match start {
        Some(config) => ApCommand::Start(config),
        None => ApCommand::Stop,
    };
    critical_section::with(|cs| *AP_COMMAND.borrow_ref_mut(cs) = Some(command));
    CONTROL.notify();
    Ok(())
}

fn ap_pending() -> bool {
    critical_section::with(|cs| AP_COMMAND.borrow_ref(cs).is_some())
}

/// The station and access point stacks. Either exists without a link.
#[derive(Clone, Copy)]
pub struct Stacks {
    pub station: Stack<'static>,
    pub access_point: Stack<'static>,
}

pub fn state() -> WifiState {
    match Link::load() {
        Link::Unconfigured => WifiState::Unconfigured,
        Link::Connecting => WifiState::Connecting,
        Link::Associated => match Probe::load() {
            Probe::Waiting => WifiState::Associated,
            Probe::Ready => WifiState::AddressReady,
            Probe::Verified => WifiState::Verified,
            Probe::Failed => WifiState::Retrying,
        },
        Link::Retrying => WifiState::Retrying,
        Link::Failed => WifiState::Failed,
    }
}
pub fn set_fault(fault: u8) {
    FAULT.store(fault, Ordering::Relaxed);
}
pub fn stats() -> WifiStats {
    WifiStats {
        associations: ASSOCIATIONS.load(Ordering::Relaxed),
        probe_successes: PROBE_SUCCESSES.load(Ordering::Relaxed),
        probe_failures: PROBE_FAILURES.load(Ordering::Relaxed),
        fault: FAULT.load(Ordering::Relaxed),
    }
}

pub fn online() -> bool {
    !suspended() && Link::load() == Link::Associated
}

/// The station's signal while it is associated.
pub fn rssi() -> Option<i8> {
    let rssi = RSSI.load(Ordering::Relaxed);
    (Link::load() == Link::Associated && rssi != i32::MIN)
        .then(|| rssi.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8)
}

/// Initialize the station and return Embassy's actual DNS/TCP/UDP capability.
///
/// None means unconfigured or failed radio initialization. Some means the stack
/// and its runner exist, not that association, DHCP or internet access succeeded.
/// The same handle survives reconnects. Compare `connection_generation()` around
/// awaited operations when a result must belong to the same association.
///
/// Stack is Copy but !Send/!Sync: pass it only among tasks on this executor. Do
/// not wrap it in an unsafe Send/global singleton. Callers own socket buffers,
/// bound DNS/connect/read/write waits, and cancel by dropping their operation and
/// socket. The four-socket pool is shared with DHCP, DNS, probe and time clients;
/// additional consumers must coordinate socket use rather than assume capacity.
/// Consuming WIFI prevents a second initialization through the safe interface.
pub async fn initialize(peripheral: WIFI<'static>, spawner: Spawner) -> Option<Stacks> {
    let station = StationConfig::default();
    let controller = match WifiController::new(
        peripheral,
        ControllerConfig::default().with_initial_config(Config::Station(station)),
    ) {
        Ok(controller) => controller,
        Err(_) => {
            Link::Failed.store();
            log::warn!(target: "wifi", "CYCLING_WIFI init_failed");
            return None;
        }
    };
    log::info!(target: "wifi",
        "CYCLING_WIFI radio_ready heap_free={}",
        esp_alloc::HEAP.free()
    );
    let rng = Rng::new();
    let seed = (u64::from(rng.random()) << 32) | u64::from(rng.random());
    let (stack, runner) = embassy_net::new(
        Interface::station(),
        embassy_net::Config::dhcpv4(Default::default()),
        // External RAM, like the access point's: only network tasks touch it.
        crate::drivers::psram::place(RESOURCES)?,
        seed,
    );
    let [a, b, c, d] = AP_ADDRESS;
    let (access_point, ap_runner) = embassy_net::new(
        Interface::access_point(),
        embassy_net::Config::ipv4_static(embassy_net::StaticConfigV4 {
            address: embassy_net::Ipv4Cidr::new(embassy_net::Ipv4Address::new(a, b, c, d), 24),
            gateway: None,
            dns_servers: Default::default(),
        }),
        // External RAM: only the network tasks touch it.
        crate::drivers::psram::place(AP_RESOURCES)?,
        seed.rotate_left(17) ^ u64::from(rng.random()),
    );
    CONTROL.with(|c| c.set_ready());
    use crate::activity::{Task, spawn};
    spawn(
        spawner,
        Task::WifiConnection,
        connection(controller).unwrap(),
    );
    spawn(spawner, Task::WifiStation, network(runner, stack).unwrap());
    spawn(
        spawner,
        Task::WifiAccessPoint,
        access_point_network(ap_runner).unwrap(),
    );
    spawn(spawner, Task::WifiVerify, verify(stack).unwrap());
    Some(Stacks {
        station: stack,
        access_point,
    })
}

/// Association generation used by existing probe/SNTP recovery validation.
/// A changed generation invalidates results tied to the previous connection.
pub fn connection_generation() -> u32 {
    GENERATION.load(Ordering::Acquire)
}

/// The next user command or an automatic recovery request, or None once a
/// power transition needs the owner's attention.
async fn next_command() -> Option<(WifiOperation, bool)> {
    loop {
        if CONTROL.with(|c| c.suspended() || c.power() == PeripheralState::Pending)
            || ap_pending()
            || ap_active()
        {
            return None;
        }
        if let Some(operation) = CONTROL.with(|c| c.take_command()) {
            return Some((operation, false));
        }
        if RECOVERY_REQUESTED.swap(false, Ordering::AcqRel)
            && RECOVERY_GENERATION.load(Ordering::Acquire) == GENERATION.load(Ordering::Acquire)
        {
            return Some((WifiOperation::Connect, true));
        }
        CONTROL.changed().await;
    }
}

fn request_recovery(generation: u32) {
    if !suspended()
        && generation == GENERATION.load(Ordering::Acquire)
        && Link::load() == Link::Associated
    {
        RECOVERY_GENERATION.store(generation, Ordering::Release);
        RECOVERY_REQUESTED.store(true, Ordering::Release);
        CONTROL.notify();
    }
}

/// Owner loop: power transitions first, then one command, automatic recovery
/// or link-loss event at a time.
#[embassy_executor::task]
async fn connection(mut controller: WifiController<'static>) {
    let mut retry = Reconnect::default();
    loop {
        if let Some(command) = critical_section::with(|cs| AP_COMMAND.borrow_ref_mut(cs).take()) {
            match command {
                ApCommand::Start(config) if !suspended() => {
                    start_access_point(&mut controller, config).await
                }
                ApCommand::Start(_) => {}
                ApCommand::Stop => stop_access_point(&mut controller, &mut retry).await,
            }
            continue;
        }
        if ap_active() {
            // The station waits, its commands stay queued, until the access
            // point stops or the device suspends Wi-Fi.
            if suspended() && power_status() == PeripheralState::Pending {
                stop_access_point(&mut controller, &mut retry).await;
            } else {
                CONTROL.changed().await;
            }
            continue;
        }
        if suspended() {
            if power_status() == PeripheralState::Pending {
                quiesce(&mut controller).await;
            } else {
                CONTROL.changed().await;
            }
            continue;
        }
        if CONTROL.with(|c| c.complete_resume()) == PeripheralState::Failed {
            CONTROL.changed().await;
            continue;
        }
        let Some((command, automatic)) = next_work(&mut controller, &mut retry).await else {
            continue;
        };
        // A suspend request may arrive while an automatic operation is waiting.
        if suspended() {
            continue;
        }
        perform(&mut controller, &mut retry, command, automatic).await;
    }
}

fn ap_active() -> bool {
    matches!(
        access_point_state(),
        device_api::server::AccessPointState::Up { .. }
            | device_api::server::AccessPointState::Starting
    )
}

fn station_config(config: Option<WifiConfig>) -> StationConfig {
    match config {
        // esp-radio offers no WPA3 threshold. WPA2 Personal still joins a WPA3
        // network through SAE, but `wpa3` no longer refuses a WPA2-only one.
        Some(config) => StationConfig::default()
            .with_ssid(ssid(config.ssid.text()))
            .with_authentication(AuthenticationMethodConfig::Wpa2Personal(password(
                config.password.text(),
            ))),
        None => StationConfig::default(),
    }
}

// `Text` bounds SSIDs to 32 bytes and passwords to 63, within esp-radio's limits.
fn ssid(text: &str) -> Ssid {
    Ssid::try_from(text).unwrap_or_default()
}

fn password(text: &str) -> Password {
    Password::try_from(text).unwrap_or_default()
}

/// Leave any association and turn the radio into a WPA2 access point.
async fn start_access_point(
    controller: &mut WifiController<'static>,
    config: device_api::server::AccessPointConfig,
) {
    use device_api::server::AccessPointState;
    ap_store(AccessPointState::Starting);
    GENERATION.fetch_add(1, Ordering::AcqRel);
    Probe::Waiting.store();
    if controller.is_connected()
        && !matches!(
            with_timeout(Duration::from_secs(5), controller.disconnect_async()).await,
            Ok(Ok(_))
        )
    {
        CONTROL.with(|c| c.mark_uncertain());
        Link::Failed.store();
        ap_store(AccessPointState::Failed);
        log::warn!(target: "wifi", "CYCLING_AP start_failed kind=disconnect");
        return;
    }
    Link::Unconfigured.store();
    AP_CLIENTS.store(0, Ordering::Relaxed);
    let access_point = RadioAccessPoint::default()
        .with_ssid(ssid(config.ssid.text()))
        .with_authentication(AuthenticationMethodConfig::Wpa2Personal(password(
            config.password.text(),
        )))
        .with_channel(6)
        .with_max_connections(4);
    match controller.set_config(&Config::AccessPoint(access_point)) {
        Ok(()) => {
            ap_store(AccessPointState::Up { clients: 0 });
            log::info!(target: "wifi", "CYCLING_AP up heap_free={}", esp_alloc::HEAP.free());
        }
        Err(_) => {
            ap_store(AccessPointState::Failed);
            log::warn!(target: "wifi", "CYCLING_AP start_failed kind=config");
        }
    }
}

/// Return the radio to the station and reconnect it when it has a network.
async fn stop_access_point(controller: &mut WifiController<'static>, retry: &mut Reconnect) {
    use device_api::server::AccessPointState;
    if access_point_state() == AccessPointState::Off {
        return;
    }
    ap_store(AccessPointState::Stopping);
    let config = critical_section::with(|cs| *CONFIGURATION.borrow_ref(cs));
    if controller
        .set_config(&Config::Station(station_config(config)))
        .is_err()
    {
        ap_store(AccessPointState::Failed);
        Link::Failed.store();
        log::warn!(target: "wifi", "CYCLING_AP stop_failed");
        return;
    }
    AP_CLIENTS.store(0, Ordering::Relaxed);
    ap_store(AccessPointState::Off);
    log::info!(target: "wifi", "CYCLING_AP off");
    if config.is_some() && !suspended() {
        retry.connect();
        connect(controller, retry, true).await;
    }
}

/// Disconnect the station and report whether it is confirmed inactive.
async fn quiesce(controller: &mut WifiController<'static>) {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    Probe::Waiting.store();
    let disconnected = if controller.is_connected() {
        matches!(
            with_timeout(Duration::from_secs(5), controller.disconnect_async()).await,
            Ok(Ok(_))
        )
    } else {
        true
    };
    if !disconnected {
        CONTROL.with(|c| c.mark_uncertain());
    }
    let quiet = disconnected && !controller.is_connected();
    let state = CONTROL.with(|c| c.suspend_outcome(quiet));
    if state == PeripheralState::Quiescent {
        Link::Unconfigured.store();
    } else {
        Link::Failed.store();
    }
    // esp-radio exposes no public stop API. This confirms station inactivity,
    // not that the Wi-Fi controller or RF domain has been powered off.
    CONTROL.with(|c| c.power_complete(true, state));
}

/// Wait for a command, a reconnect deadline or the loss of the association.
async fn next_work(
    controller: &mut WifiController<'static>,
    retry: &mut Reconnect,
) -> Option<(WifiOperation, bool)> {
    // Controller events are authoritative here. Embassy's link flag is updated by
    // another task and can remain true after the disconnect event; polling an
    // already-disconnected controller against that stale flag would never yield.
    if controller.is_connected() {
        loop {
            RSSI.store(controller.rssi().unwrap_or(i32::MIN), Ordering::Relaxed);
            match select3(
                controller.wait_for_disconnect_async(),
                next_command(),
                Timer::after(RSSI_EVERY),
            )
            .await
            {
                Either3::First(_) => {
                    GENERATION.fetch_add(1, Ordering::AcqRel);
                    Link::Failed.store();
                    Probe::Waiting.store();
                    CONTROL.with(|c| {
                        if !c.has_command() {
                            c.complete(Some(ControlError::LinkLost));
                        }
                    });
                    Timer::after_millis(1).await;
                    return None;
                }
                Either3::Second(operation) => return operation,
                Either3::Third(()) => {}
            }
        }
    } else if retry.requested() {
        match select(next_command(), Timer::after_secs(retry.delay())).await {
            Either::First(command) => command,
            Either::Second(()) => Some((WifiOperation::Connect, true)),
        }
    } else {
        next_command().await
    }
}

async fn perform(
    controller: &mut WifiController<'static>,
    retry: &mut Reconnect,
    command: WifiOperation,
    automatic: bool,
) {
    match command {
        WifiOperation::Connect if !automatic => retry.connect(),
        WifiOperation::Configure(_) | WifiOperation::Disconnect => retry.disconnect(),
        _ => {}
    }
    match command {
        WifiOperation::Scan => scan(controller, automatic).await,
        WifiOperation::Configure(config) => {
            if leave_association(controller, automatic).await {
                configure(controller, config, automatic);
            }
        }
        WifiOperation::Disconnect => {
            if leave_association(controller, automatic).await {
                CONTROL.with(|c| c.finish(automatic, None));
            }
        }
        WifiOperation::Connect => {
            if leave_association(controller, automatic).await {
                connect(controller, retry, automatic).await;
            }
        }
    }
}

async fn scan(controller: &mut WifiController<'static>, automatic: bool) {
    CONTROL.clear_discoveries();
    match with_timeout(
        Duration::from_secs(15),
        controller.scan_async(&ScanConfig::default().with_max(DISCOVERIES)),
    )
    .await
    {
        Ok(Ok(aps)) => {
            CONTROL.update_discoveries(|found| {
                for (slot, ap) in found.iter_mut().zip(aps.iter()) {
                    if let Some(ssid) = Text::new(ap.ssid.as_str().as_bytes()) {
                        *slot = Some(NetworkDiscovery {
                            ssid,
                            rssi: ap.signal_strength,
                            secure: ap
                                .auth_method
                                .is_some_and(|method| method != AuthenticationMethod::None),
                        });
                    }
                }
            });
            CONTROL.with(|c| c.finish(automatic, None));
        }
        Err(_) => {
            CONTROL.with(|c| c.mark_uncertain());
            CONTROL.with(|c| c.finish(automatic, Some(ControlError::ScanTimeout)));
        }
        Ok(Err(_)) => CONTROL.with(|c| c.finish(automatic, Some(ControlError::ScanFailed))),
    }
}

/// Invalidate the current association and disconnect before a station change.
/// Returns false, with the failure reported, when the disconnect is unconfirmed.
async fn leave_association(controller: &mut WifiController<'static>, automatic: bool) -> bool {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    Probe::Waiting.store();
    if controller.is_connected() {
        Link::Retrying.store();
        if !matches!(
            with_timeout(Duration::from_secs(5), controller.disconnect_async()).await,
            Ok(Ok(_))
        ) {
            CONTROL.with(|c| c.mark_uncertain());
            Link::Failed.store();
            CONTROL.with(|c| c.finish(automatic, Some(ControlError::DisconnectFailed)));
            return false;
        }
    }
    Link::Unconfigured.store();
    true
}

fn configure(
    controller: &mut WifiController<'static>,
    config: Option<WifiConfig>,
    automatic: bool,
) {
    if config.is_some() {
        if controller
            .set_config(&Config::Station(station_config(config)))
            .is_err()
        {
            CONTROL.with(|c| c.finish(automatic, Some(ControlError::ConfigurationFailed)));
            return;
        }
    }
    critical_section::with(|cs| *CONFIGURATION.borrow_ref_mut(cs) = config);
    CONTROL.with(|c| c.finish(automatic, None));
}

async fn connect(controller: &mut WifiController<'static>, retry: &mut Reconnect, automatic: bool) {
    if critical_section::with(|cs| CONFIGURATION.borrow_ref(cs).is_none()) {
        retry.disconnect();
        CONTROL.with(|c| c.finish(automatic, Some(ControlError::Unconfigured)));
        return;
    }
    Link::Connecting.store();
    match with_timeout(Duration::from_secs(20), controller.connect_async()).await {
        Ok(Ok(_)) => {
            retry.recovered();
            ASSOCIATIONS.fetch_add(1, Ordering::Relaxed);
            GENERATION.fetch_add(1, Ordering::AcqRel);
            Link::Associated.store();
            CONTROL.with(|c| c.finish(automatic, None));
        }
        result => {
            // disconnect_async refuses a connecting station, so a timeout
            // cannot prove that the attempt has stopped. Keep power blocked.
            if result.is_err() {
                CONTROL.with(|c| c.mark_uncertain());
            }
            if controller.is_connected()
                && !matches!(
                    with_timeout(Duration::from_secs(5), controller.disconnect_async()).await,
                    Ok(Ok(_))
                )
            {
                CONTROL.with(|c| c.mark_uncertain());
            }
            Link::Failed.store();
            let error = match result {
                Err(_) => ControlError::ConnectTimeout,
                Ok(Err(ConnectionError::Failed(info))) => refusal(info.reason),
                Ok(_) => ControlError::ConnectFailed,
            };
            CONTROL.with(|c| c.finish(automatic, Some(error)));
        }
    }
}

/// What the station's disconnect reason says about a failed join. A wrong
/// WPA2 password shows as a handshake that times out or fails: the access
/// point never says "wrong password" outright.
fn refusal(reason: DisconnectReason) -> ControlError {
    match reason {
        DisconnectReason::FourWayHandshakeTimeout
        | DisconnectReason::HandshakeTimeout
        | DisconnectReason::AuthenticationFailed
        | DisconnectReason::_802_1xAuthenticationFailed => ControlError::WrongPassword,
        DisconnectReason::NoAccessPointFound
        | DisconnectReason::NoAccessPointFoundWithCompatibleSecurity => {
            ControlError::NetworkNotFound
        }
        _ => ControlError::ConnectFailed,
    }
}

#[embassy_executor::task]
async fn network(mut runner: Runner<'static, Interface>, stack: Stack<'static>) {
    let publish = async {
        let changes = STATION_CONFIG.sender();
        loop {
            stack.wait_config_up().await;
            publish_address(stack);
            changes.send(());
            // The stack wakes this wait on every configuration it applies,
            // a renewed lease's new address included.
            let mut down = core::pin::pin!(stack.wait_config_down());
            core::future::poll_fn(|context| {
                publish_address(stack);
                down.as_mut().poll(context)
            })
            .await;
            publish_address(stack);
            changes.send(());
        }
    };
    join(runner.run(), publish).await;
}

#[embassy_executor::task]
async fn access_point_network(mut runner: Runner<'static, Interface>) {
    runner.run().await
}

/// DHCP for phones on the access point: addresses only, no router or DNS,
/// so a phone keeps its cellular route for everything else.
#[embassy_executor::task]
pub async fn access_point_dhcp(stack: Stack<'static>) {
    let mut rx_meta = [PacketMetadata::EMPTY; 2];
    let mut tx_meta = [PacketMetadata::EMPTY; 2];
    // One DHCP message each way, in external RAM.
    const MESSAGE: usize = 640;
    const REPLY: usize = firmware_services::dhcp_server::REPLY_SIZE;
    let Some(block) = crate::drivers::psram::zeroed(3 * MESSAGE + REPLY) else {
        log::warn!(target: "wifi", "CYCLING_AP dhcp_no_memory");
        return;
    };
    let (rx, rest) = block.split_at_mut(MESSAGE);
    let (tx, rest) = rest.split_at_mut(MESSAGE);
    let (request, reply) = rest.split_at_mut(MESSAGE);
    let Ok(reply) = <&mut [u8; REPLY]>::try_from(reply) else {
        return;
    };
    let mut socket = UdpSocket::new(stack, &mut rx_meta, rx, &mut tx_meta, tx);
    if socket.bind(67).is_err() {
        log::warn!(target: "wifi", "CYCLING_AP dhcp_bind_failed");
        return;
    }
    let mut server = firmware_services::dhcp_server::Server::new(AP_ADDRESS);
    let broadcast =
        embassy_net::IpEndpoint::new(embassy_net::IpAddress::v4(255, 255, 255, 255), 68);
    loop {
        let Ok((length, _)) = socket.recv_from(request).await else {
            continue;
        };
        let now = Instant::now().as_millis();
        if let Some(n) = server.handle(&request[..length], now, reply)
            && socket.send_to(&reply[..n], broadcast).await.is_err()
        {
            log::warn!(target: "wifi", "CYCLING_AP dhcp_send_failed");
        }
        AP_CLIENTS.store(server.bound(now).min(255) as u8, Ordering::Relaxed);
    }
}

#[embassy_executor::task]
async fn verify(stack: Stack<'static>) {
    let mut successes = 0u32;
    let mut probe_failures = 0u8;
    let mut dhcp_failures = 0u8;
    loop {
        // Do not spin on a stale DHCP snapshot after the radio has disconnected.
        // The network runner needs executor time to publish configuration-down.
        if !online() {
            Timer::after_millis(50).await;
            continue;
        }

        if with_timeout(Duration::from_secs(20), config_up(stack))
            .await
            .is_err()
        {
            log::warn!(target: "wifi", "CYCLING_WIFI dhcp_failed kind=timeout");
            Probe::Failed.store();
            if Link::load() == Link::Associated {
                let generation = GENERATION.load(Ordering::Relaxed);
                let delay = firmware_services::network::retry_delay_secs(dhcp_failures);
                dhcp_failures = dhcp_failures.saturating_add(1);
                log::info!(target: "wifi", "CYCLING_WIFI dhcp_retry_in_s={}", delay);
                Timer::after_secs(delay).await;
                if generation == GENERATION.load(Ordering::Relaxed)
                    && Link::load() == Link::Associated
                    && !stack.is_config_up()
                {
                    request_recovery(generation);
                }
            }
            continue;
        }
        if !online() {
            continue;
        }
        dhcp_failures = 0;
        let generation = GENERATION.load(Ordering::Relaxed);
        Probe::Ready.store();
        log::info!(target: "wifi", "CYCLING_WIFI dhcp_ready");
        let result = with_timeout(Duration::from_secs(15), probe(stack)).await;
        if suspended()
            || generation != GENERATION.load(Ordering::Relaxed)
            || Link::load() != Link::Associated
            || !stack.is_config_up()
        {
            log::info!(target: "wifi", "CYCLING_WIFI request_stale");
            Probe::Waiting.store();
            continue;
        }
        match result {
            Ok(Ok(())) => {
                successes = successes.saturating_add(1);
                PROBE_SUCCESSES.fetch_add(1, Ordering::Relaxed);
                probe_failures = 0;
                Probe::Verified.store();
                log::info!(target: "wifi",
                    "CYCLING_WIFI http_verified count={} heap_free={}",
                    successes,
                    esp_alloc::HEAP.free()
                );
                config_down(stack).await;
                continue;
            }
            Ok(Err(kind)) => {
                PROBE_FAILURES.fetch_add(1, Ordering::Relaxed);
                Probe::Failed.store();
                log::warn!(target: "wifi", "CYCLING_WIFI request_failed kind={}", kind);
            }
            Err(_) => {
                PROBE_FAILURES.fetch_add(1, Ordering::Relaxed);
                Probe::Failed.store();
                log::warn!(target: "wifi", "CYCLING_WIFI request_failed kind=timeout");
            }
        }
        let delay = firmware_services::network::retry_delay_secs(probe_failures);
        probe_failures = probe_failures.saturating_add(1);
        log::info!(target: "wifi", "CYCLING_WIFI request_retry_in_s={}", delay);
        let _ = with_timeout(Duration::from_secs(delay), config_down(stack)).await;
    }
}

/// Returns the failure kind logged by `verify`.
async fn probe(stack: Stack<'static>) -> Result<(), &'static str> {
    // `TEST n` injects these failures through FAULT.
    if FAULT.load(Ordering::Relaxed) == 1 {
        return Err("injected_dns");
    }
    let addresses = stack
        .dns_query(firmware_services::network::PROBE_HOST, DnsQueryType::A)
        .await
        .map_err(|_| "dns")?;
    if FAULT.load(Ordering::Relaxed) == 2 {
        return Err("injected_request");
    }
    let host = *addresses.first().ok_or("dns_empty")?;
    let mut rx = [0; 1024];
    let mut tx = [0; 512];
    let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
    socket.set_timeout(Some(Duration::from_secs(10)));
    socket.connect((host, 80)).await.map_err(|_| "connect")?;
    let mut request = firmware_services::network::PROBE_REQUEST;
    while !request.is_empty() {
        let n = socket.write(request).await.map_err(|_| "write")?;
        if n == 0 {
            return Err("write_zero");
        }
        request = &request[n..];
    }
    let mut response = [0u8; 4096];
    let mut used = 0;
    loop {
        if used == response.len() {
            return Err("response_large");
        }
        let n = socket
            .read(&mut response[used..])
            .await
            .map_err(|_| "read")?;
        if n == 0 {
            break;
        }
        used += n;
    }
    firmware_services::network::verified_response(&response[..used])
        .then_some(())
        .ok_or("response")
}

#[embassy_executor::task]
pub async fn time_sync(stack: Stack<'static>) {
    let mut retry_not_before = 0u64;
    loop {
        config_up(stack).await;
        let mut failures = 0u8;
        while stack.is_config_up() {
            if suspended() {
                Timer::after_millis(50).await;
                continue;
            }
            let now = Instant::now().as_millis();
            if now < retry_not_before {
                if matches!(
                    select(
                        config_down(stack),
                        Timer::after_millis(retry_not_before - now),
                    )
                    .await,
                    Either::First(_)
                ) {
                    break;
                }
                continue;
            }
            firmware_services::network_time::set_syncing(true);
            let generation = connection_generation();
            let result = with_timeout(Duration::from_secs(10), sync_time(stack)).await;
            let current =
                !suspended() && generation == connection_generation() && stack.is_config_up();
            match result {
                Ok(Ok((timestamp, rtt_ms))) if current => {
                    let now = Instant::now().as_millis();
                    firmware_services::network_time::offer(
                        firmware_services::network_time::Anchor::new(
                            firmware_services::network_time::Source::Sntp,
                            timestamp.unix_ms(),
                            now,
                        ),
                    );
                    failures = 0;
                    log::info!(target: "wifi",
                        "CYCLING_TIME synced unix={} stratum={} rtt_ms={}",
                        timestamp.unix_seconds, timestamp.stratum, rtt_ms
                    );
                    match select(config_down(stack), Timer::after_secs(60 * 60)).await {
                        Either::First(_) => firmware_services::network_time::set_syncing(false),
                        Either::Second(_) => {}
                    }
                }
                result => {
                    firmware_services::network_time::set_syncing(false);
                    if current {
                        if matches!(result, Ok(Err(SyncError::Denied))) {
                            log::info!(target: "wifi", "CYCLING_TIME sync_disabled kind=denied until=restart");
                            return;
                        }
                        let (kind, delay) = if matches!(result, Ok(Err(SyncError::RateLimited))) {
                            retry_not_before = Instant::now().as_millis() + 15 * 60 * 1_000;
                            ("rate_limited", 15 * 60)
                        } else {
                            let delay = firmware_services::network::retry_delay_secs(failures);
                            failures = failures.saturating_add(1);
                            ("request", delay)
                        };
                        log::info!(target: "wifi",
                            "CYCLING_TIME sync_failed kind={} retry_in_s={}",
                            kind, delay
                        );
                        if matches!(
                            select(config_down(stack), Timer::after_secs(delay)).await,
                            Either::First(_)
                        ) {
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// Why one SNTP exchange failed. Only server refusals change the retry policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncError {
    /// DNS, socket or response transport failed; retry with backoff.
    Request,
    /// The server answered with an unusable packet; retry with backoff.
    InvalidResponse,
    /// Kiss-o'-death RATE: wait the fixed rate-limit interval.
    RateLimited,
    /// Kiss-o'-death DENY/RSTR: stop syncing until restart.
    Denied,
}

async fn sync_time(stack: Stack<'static>) -> Result<(Timestamp, u64), SyncError> {
    let addresses = with_timeout(
        Duration::from_secs(5),
        stack.dns_query("time.cloudflare.com", DnsQueryType::A),
    )
    .await
    .map_err(|_| SyncError::Request)?
    .map_err(|_| SyncError::Request)?;
    let host = *addresses.first().ok_or(SyncError::Request)?;
    let mut rx_meta = [PacketMetadata::EMPTY];
    let mut tx_meta = [PacketMetadata::EMPTY];
    let mut socket_rx = [0; 512];
    let mut tx = [0; 48];
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut socket_rx, &mut tx_meta, &mut tx);
    socket.bind(0).map_err(|_| SyncError::Request)?;
    let mut request = [0u8; 48];
    request[0] = 0x23;
    let sent_ms = Instant::now().as_millis();
    let origin = sent_ms.to_be_bytes();
    request[40..48].copy_from_slice(&origin);
    socket
        .send_to(&request, (host, 123))
        .await
        .map_err(|_| SyncError::Request)?;
    let mut response = [0; 512];
    let (length, source) = with_timeout(Duration::from_secs(5), socket.recv_from(&mut response))
        .await
        .map_err(|_| SyncError::Request)?
        .map_err(|_| SyncError::Request)?;
    let timestamp = firmware_services::network_time::parse_response(
        &response[..length],
        &origin,
        source.endpoint == (host, 123).into(),
    )
    .map_err(|error| match error {
        ParseError::RateLimited => SyncError::RateLimited,
        ParseError::Denied => SyncError::Denied,
        _ => SyncError::InvalidResponse,
    })?;
    Ok((
        timestamp,
        Instant::now().as_millis().saturating_sub(sent_ms),
    ))
}
