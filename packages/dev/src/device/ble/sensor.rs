use super::*;
use crate::console::{self, Console, Reply};
use bluer::UuidExt as _;
use bluer::adv::{Advertisement, Type as AdvType};
use bluer::gatt::local::{
    Application, Characteristic, CharacteristicNotifier, CharacteristicNotify,
    CharacteristicNotifyMethod, Service,
};
use tokio::sync::{mpsc, oneshot};

const HR_SERVICE: u16 = 0x180d;
const HR_MEASUREMENT: u16 = 0x2a37;
const CSC_SERVICE: u16 = 0x1816;
const CSC_MEASUREMENT: u16 = 0x2a5b;

const HR_BPM: u8 = 137;
const CSC_RPM: u16 = 90;
const CSC_STEP_REVS: u16 = 3;
const CSC_STEP_TICKS: u16 = 2048;

const NOTIFICATIONS: usize = 4;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TIMEOUT: Duration = Duration::from_secs(120);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const NOTIFY_INTERVAL: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const SETTLE_DELAY: Duration = Duration::from_millis(250);
const UNREGISTER_SETTLE: Duration = Duration::from_millis(200);
const ADV_TIMEOUT_SLACK: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Hr,
    Csc,
}

impl Profile {
    fn parse(word: &str) -> Result<Self> {
        match word {
            "hr" => Ok(Self::Hr),
            "csc" => Ok(Self::Csc),
            _ => Err("usage: cargo dev ble-sensor hr|csc [--timeout S]".into()),
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Hr => "hr",
            Self::Csc => "csc",
        }
    }

    fn command_token(self) -> &'static str {
        match self {
            Self::Hr => "HR",
            Self::Csc => "CSC",
        }
    }

    fn service_short(self) -> u16 {
        match self {
            Self::Hr => HR_SERVICE,
            Self::Csc => CSC_SERVICE,
        }
    }

    fn characteristic_short(self) -> u16 {
        match self {
            Self::Hr => HR_MEASUREMENT,
            Self::Csc => CSC_MEASUREMENT,
        }
    }

    fn service_uuid(self) -> Uuid {
        Uuid::from_u16(self.service_short())
    }

    fn characteristic_uuid(self) -> Uuid {
        Uuid::from_u16(self.characteristic_short())
    }

    fn expected_reading(self) -> (&'static str, u16) {
        match self {
            Self::Hr => ("heart_bpm", u16::from(HR_BPM)),
            Self::Csc => ("cadence_rpm", CSC_RPM),
        }
    }

    fn payload(self, step: u16) -> Vec<u8> {
        match self {
            Self::Hr => hr_payload().to_vec(),
            Self::Csc => csc_payload(step).to_vec(),
        }
    }
}

/// 8-bit Heart Rate Measurement with sensor contact supported and detected.
fn hr_payload() -> [u8; 2] {
    [0x06, HR_BPM]
}

/// CSC Measurement with crank revolution data only (flags = 0x02).
/// Each step adds 3 revolutions and 2048 ticks (2.0 s at 1024 Hz) for 90.0 rpm.
fn csc_payload(step: u16) -> [u8; 5] {
    let revolutions = step.wrapping_mul(CSC_STEP_REVS);
    let event_time = step.wrapping_mul(CSC_STEP_TICKS);
    let [rev_lo, rev_hi] = revolutions.to_le_bytes();
    let [time_lo, time_hi] = event_time.to_le_bytes();
    [0x02, rev_lo, rev_hi, time_lo, time_hi]
}

fn device_name(profile: Profile, nonce: u32) -> String {
    format!("C606-{}-{:04x}", profile.command_token(), nonce & 0xffff)
}

#[derive(Debug, PartialEq, Eq)]
struct Config {
    profile: Profile,
    timeout: Duration,
}

fn parse_args(mut args: Args) -> Result<Config> {
    let timeout = match args.seconds("timeout")? {
        Some(value) => value.clamp(MIN_TIMEOUT, MAX_TIMEOUT),
        None => DEFAULT_TIMEOUT,
    };
    let rest = args.rest()?;
    let [kind] = rest.as_slice() else {
        return Err("usage: cargo dev ble-sensor hr|csc [--timeout S]".into());
    };
    Ok(Config {
        profile: Profile::parse(kind)?,
        timeout,
    })
}

#[derive(Clone, Copy)]
struct Timings {
    total: Duration,
    command: Duration,
    disconnect: Duration,
    interval: Duration,
    poll: Duration,
    settle: Duration,
    notifications: usize,
}

impl Timings {
    fn production(total: Duration) -> Self {
        Self {
            total,
            command: COMMAND_TIMEOUT,
            disconnect: DISCONNECT_TIMEOUT,
            interval: NOTIFY_INTERVAL,
            poll: POLL_INTERVAL,
            settle: SETTLE_DELAY,
            notifications: NOTIFICATIONS,
        }
    }
}

struct Report {
    profile: Profile,
    device_name: String,
    notifications_sent: usize,
    ble_sensor_status: Option<String>,
    sensors: Option<String>,
    ride_status: Option<String>,
    observed: Option<u16>,
    observed_from: Option<&'static str>,
    disconnected: bool,
}

impl Report {
    fn new(profile: Profile, device_name: String) -> Self {
        Self {
            profile,
            device_name,
            notifications_sent: 0,
            ble_sensor_status: None,
            sensors: None,
            ride_status: None,
            observed: None,
            observed_from: None,
            disconnected: false,
        }
    }

    fn json(&self, error: Option<&str>) -> Value {
        let (field, expected) = self.profile.expected_reading();
        let mut value = json!({
            "profile": self.profile.slug(),
            "device_name": self.device_name,
            "service": format!("{:04x}", self.profile.service_short()),
            "characteristic": format!("{:04x}", self.profile.characteristic_short()),
            "notifications_sent": self.notifications_sent,
            "expected": { "field": field, "value": expected },
            "disconnected": self.disconnected,
            "passed": error.is_none(),
        });
        if let Some(observed) = self.observed {
            value["observed"] = json!(observed);
        }
        if let Some(source) = self.observed_from {
            value["observed_from"] = json!(source);
        }
        if let Some(status) = &self.ble_sensor_status {
            value["ble_sensor_status"] = json!(status);
        }
        if let Some(sensors) = &self.sensors {
            value["sensors"] = json!(sensors);
        }
        if let Some(ride_status) = &self.ride_status {
            value["ride_status"] = json!(ride_status);
        }
        if let Some(error) = error {
            value["error"] = json!(error);
        }
        value
    }
}

trait CommandRunner {
    fn command(&mut self, line: &str, timeout: Duration) -> impl Future<Output = Result<Reply>>;
}

trait Notifier {
    fn is_stopped(&self) -> bool;
    fn stopped(&self) -> impl Future<Output = ()>;
    fn notify(&mut self, value: Vec<u8>) -> impl Future<Output = Result<()>>;
}

impl Notifier for CharacteristicNotifier {
    fn is_stopped(&self) -> bool {
        CharacteristicNotifier::is_stopped(self)
    }

    fn stopped(&self) -> impl Future<Output = ()> {
        CharacteristicNotifier::stopped(self)
    }

    async fn notify(&mut self, value: Vec<u8>) -> Result<()> {
        CharacteristicNotifier::notify(self, value)
            .await
            .map_err(|e| format!("BLE notify failed: {e}"))
    }
}

struct UsbRequest {
    line: String,
    timeout: Duration,
    reply: oneshot::Sender<Result<Reply>>,
}

/// Runs blocking USB console exchanges off the single-threaded Tokio runtime
/// so BlueZ D-Bus GATT callbacks and notification timers stay responsive.
struct UsbConsole {
    tx: mpsc::Sender<UsbRequest>,
}

impl UsbConsole {
    fn open(port: &usb::Port) -> Result<Self> {
        let mut console = Console::open(port, "/dev/null".as_ref())?;
        let (tx, mut rx) = mpsc::channel::<UsbRequest>(1);
        std::thread::Builder::new()
            .name("ble-sensor-usb".into())
            .spawn(move || {
                while let Some(request) = rx.blocking_recv() {
                    let result = console.command(&request.line, request.timeout);
                    let _ = request.reply.send(result);
                }
            })
            .map_err(|_| "could not start USB console worker")?;
        Ok(Self { tx })
    }
}

impl CommandRunner for UsbConsole {
    async fn command(&mut self, line: &str, timeout: Duration) -> Result<Reply> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(UsbRequest {
                line: line.to_owned(),
                timeout,
                reply: reply_tx,
            })
            .await
            .map_err(|_| "USB console worker stopped")?;
        within(
            timeout + COMMAND_TIMEOUT + Duration::from_secs(1),
            &format!("USB command {line}"),
            reply_rx,
        )
        .await?
        .map_err(|_| String::from("USB console worker dropped reply"))?
    }
}

enum StatusState {
    Connected,
    Pending,
}

fn classify_connect_status(profile: Profile, reply: &Reply) -> Result<StatusState> {
    if reply.status == "BUSY" {
        return Ok(StatusState::Pending);
    }
    if reply.status != "OK" {
        return Err(format!(
            "BLE SENSOR STATUS refused: {} {}",
            reply.status, reply.data
        ));
    }
    let fields = reply.fields();
    if let Some(actual) = fields.get("profile")
        && actual != profile.command_token()
    {
        return Err(format!(
            "BLE SENSOR STATUS reported profile={actual}, expected {}",
            profile.command_token()
        ));
    }
    match fields.get("sensor").map(String::as_str) {
        Some("connected") => Ok(StatusState::Connected),
        Some("starting" | "scanning" | "connecting" | "discovering" | "retry") => {
            Ok(StatusState::Pending)
        }
        Some(other) => Err(format!(
            "BLE sensor stopped in sensor={other} ({})",
            reply.data
        )),
        None => Err(format!(
            "BLE SENSOR STATUS missing sensor= ({})",
            reply.data
        )),
    }
}

fn require_connected_status(profile: Profile, reply: &Reply) -> Result<()> {
    if reply.status != "OK" {
        return Err(format!(
            "BLE SENSOR STATUS refused: {} {}",
            reply.status, reply.data
        ));
    }
    let fields = reply.fields();
    let sensor = fields.get("sensor").map(String::as_str);
    let actual_profile = fields.get("profile").map(String::as_str);
    if sensor != Some("connected") || actual_profile != Some(profile.command_token()) {
        return Err(format!(
            "expected BLE SENSOR STATUS sensor=connected profile={}, got {}",
            profile.command_token(),
            reply.data
        ));
    }
    Ok(())
}

fn parse_expected_reading(key: &str, expected: u16, raw: &str, source: &str) -> Result<u16> {
    let parsed = raw
        .parse::<u16>()
        .map_err(|_| format!("{source} reported {key}={raw}, expected {expected}"))?;
    if parsed != expected {
        return Err(format!(
            "{source} reported {key}={parsed}, expected {expected}"
        ));
    }
    Ok(parsed)
}

fn cleanup_error(result: Result<()>, reason: &str) -> Result<()> {
    Err(match result {
        Err(original) => format!("{original}; {reason}"),
        Ok(()) => reason.into(),
    })
}

async fn disconnect(console: &mut impl CommandRunner, timings: Timings) -> Result<()> {
    let reply = console
        .command("BLE SENSOR DISCONNECT", timings.command)
        .await
        .map_err(|e| format!("BLE SENSOR DISCONNECT failed: {e}"))?;
    if reply.status != "OK" {
        return Err(format!(
            "BLE SENSOR DISCONNECT refused: {} {}",
            reply.status, reply.data
        ));
    }
    if reply.fields().get("sensor").map(String::as_str) == Some("idle") {
        return Ok(());
    }
    let deadline = Instant::now() + timings.disconnect;
    let mut last = reply.data;
    while Instant::now() < deadline {
        tokio::time::sleep(timings.poll).await;
        match console.command("BLE SENSOR STATUS", timings.command).await {
            Ok(status) if status.status == "OK" => {
                if status.fields().get("sensor").map(String::as_str) == Some("idle") {
                    return Ok(());
                }
                last = status.data;
            }
            Ok(status) => last = format!("{} {}", status.status, status.data),
            Err(error) => last = error,
        }
    }
    Err(format!("BLE SENSOR DISCONNECT did not reach idle ({last})"))
}

async fn exchange<C: CommandRunner, N: Notifier>(
    profile: Profile,
    name: &str,
    console: &mut C,
    notify_rx: &mut mpsc::Receiver<N>,
    timings: Timings,
    should_disconnect: &mut bool,
    report: &mut Report,
) -> Result<()> {
    let connect_cmd = format!("BLE SENSOR CONNECT {} {name}", profile.command_token());
    *should_disconnect = true;
    let reply = console
        .command(&connect_cmd, timings.command)
        .await
        .map_err(|e| format!("USB {connect_cmd} failed: {e}"))?;
    match reply.status.as_str() {
        "OK" | "ACCEPTED" => {
            let fields = reply.fields();
            if let Some(actual) = fields.get("profile")
                && actual != profile.command_token()
            {
                return Err(format!(
                    "{connect_cmd} reported profile={actual}, expected {}",
                    profile.command_token()
                ));
            }
            if fields.get("sensor").map(String::as_str) == Some("failed") {
                return Err(format!("{connect_cmd} failed immediately ({})", reply.data));
            }
        }
        _ => {
            *should_disconnect = false;
            return Err(format!(
                "{connect_cmd} refused: {} {}",
                reply.status, reply.data
            ));
        }
    }

    let mut notifier: Option<N> = None;
    loop {
        while let Ok(fresh) = notify_rx.try_recv() {
            if !fresh.is_stopped() {
                notifier = Some(fresh);
            }
        }
        if notifier.as_ref().is_some_and(Notifier::is_stopped) {
            notifier = None;
        }
        let reply = console
            .command("BLE SENSOR STATUS", timings.command)
            .await
            .map_err(|e| format!("USB BLE SENSOR STATUS failed: {e}"))?;
        report.ble_sensor_status = Some(reply.data.clone());
        let device_connected = matches!(
            classify_connect_status(profile, &reply)?,
            StatusState::Connected
        );
        if notifier.as_ref().is_some_and(|n| !n.is_stopped()) && device_connected {
            break;
        }
        tokio::select! {
            received = notify_rx.recv(), if notifier.is_none() => {
                match received {
                    Some(fresh) if !fresh.is_stopped() => notifier = Some(fresh),
                    Some(_) => {}
                    None => return Err("notification channel closed before subscription".into()),
                }
            }
            () = tokio::time::sleep(timings.poll) => {}
        }
    }
    let mut notifier = notifier.expect("notifier present when connected");

    for step in 0..timings.notifications {
        if notifier.is_stopped() {
            return Err(format!(
                "notification session stopped after {} notifications",
                report.notifications_sent
            ));
        }
        notifier.notify(profile.payload(step as u16)).await?;
        report.notifications_sent += 1;
        let wait = if step + 1 < timings.notifications {
            timings.interval
        } else {
            timings.settle
        };
        tokio::select! {
            () = notifier.stopped() => {
                return Err(format!(
                    "notification session stopped after {} notifications",
                    report.notifications_sent
                ));
            }
            () = tokio::time::sleep(wait) => {}
        }
    }

    let status = console
        .command("BLE SENSOR STATUS", timings.command)
        .await
        .map_err(|e| format!("USB BLE SENSOR STATUS failed: {e}"))?;
    report.ble_sensor_status = Some(status.data.clone());
    require_connected_status(profile, &status)?;

    let sensors = console
        .command("SENSORS", timings.command)
        .await
        .map_err(|e| format!("USB SENSORS failed: {e}"))?;
    if sensors.status != "OK" {
        return Err(format!(
            "SENSORS refused: {} {}",
            sensors.status, sensors.data
        ));
    }
    report.sensors = Some(sensors.data.clone());

    let (expected_key, expected_value) = profile.expected_reading();
    let sensor_fields = sensors.fields();
    let (observed, source) = if let Some(raw) = sensor_fields.get(expected_key) {
        (
            parse_expected_reading(expected_key, expected_value, raw, "SENSORS")?,
            "SENSORS",
        )
    } else {
        let ride = console
            .command("RIDE STATUS", timings.command)
            .await
            .map_err(|e| format!("USB RIDE STATUS failed: {e}"))?;
        if ride.status != "OK" {
            return Err(format!(
                "RIDE STATUS refused: {} {}",
                ride.status, ride.data
            ));
        }
        report.ride_status = Some(ride.data.clone());
        let ride_fields = ride.fields();
        let raw = ride_fields.get(expected_key).ok_or_else(|| {
            format!(
                "neither SENSORS nor RIDE STATUS reported {expected_key} (SENSORS: {}; RIDE STATUS: {})",
                sensors.data, ride.data
            )
        })?;
        (
            parse_expected_reading(expected_key, expected_value, raw, "RIDE STATUS")?,
            "RIDE STATUS",
        )
    };
    report.observed = Some(observed);
    report.observed_from = Some(source);
    Ok(())
}

async fn run_session<C: CommandRunner, N: Notifier>(
    profile: Profile,
    name: String,
    console: &mut C,
    notify_rx: &mut mpsc::Receiver<N>,
    timings: Timings,
) -> (Report, Result<()>) {
    let mut report = Report::new(profile, name.clone());
    let mut should_disconnect = false;
    let mut result = within(
        timings.total,
        "BLE sensor session",
        exchange(
            profile,
            &name,
            console,
            notify_rx,
            timings,
            &mut should_disconnect,
            &mut report,
        ),
    )
    .await
    .and_then(|inner| inner);

    if should_disconnect {
        match disconnect(console, timings).await {
            Ok(()) => report.disconnected = true,
            Err(reason) => result = cleanup_error(result, &reason),
        }
    }
    (report, result)
}

fn gatt_application(
    profile: Profile,
    notify_tx: mpsc::Sender<CharacteristicNotifier>,
) -> Application {
    Application {
        services: vec![Service {
            uuid: profile.service_uuid(),
            primary: true,
            characteristics: vec![Characteristic {
                uuid: profile.characteristic_uuid(),
                notify: Some(CharacteristicNotify {
                    notify: true,
                    indicate: false,
                    method: CharacteristicNotifyMethod::Fun(Box::new(move |notifier| {
                        let tx = notify_tx.clone();
                        Box::pin(async move {
                            let _ = tx.try_send(notifier);
                        })
                    })),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn advertisement(profile: Profile, name: String, timeout: Duration) -> Advertisement {
    Advertisement {
        advertisement_type: AdvType::Peripheral,
        service_uuids: [profile.service_uuid()].into(),
        local_name: Some(name),
        discoverable: Some(true),
        timeout: Some(timeout),
        ..Default::default()
    }
}

pub(super) async fn run(
    args: Args,
    paths: &Paths,
    lock: &usb::DeviceLock,
    port: Option<&str>,
) -> Result<ExitCode> {
    let config = parse_args(args)?;
    let port = lock.port(port, paths)?;
    let session = bluer::Session::new()
        .await
        .map_err(|e| format!("BlueZ: {e}"))?;
    let adapter = session
        .default_adapter()
        .await
        .map_err(|_| "no Bluetooth adapter on this machine")?;
    if !adapter
        .is_powered()
        .await
        .map_err(|e| format!("{}: {e}", adapter.name()))?
    {
        return Err(format!("{} is powered off", adapter.name()));
    }
    let mut console = UsbConsole::open(&port)?;
    let name = device_name(config.profile, console::random_u32());
    let (notify_tx, mut notify_rx) = mpsc::channel(4);
    let app_handle = adapter
        .serve_gatt_application(gatt_application(config.profile, notify_tx))
        .await
        .map_err(|e| format!("GATT application: {e}"))?;
    let adv_timeout = (config.timeout + ADV_TIMEOUT_SLACK).min(MAX_TIMEOUT + ADV_TIMEOUT_SLACK);
    let adv_handle = adapter
        .advertise(advertisement(config.profile, name.clone(), adv_timeout))
        .await
        .map_err(|e| format!("BLE advertisement: {e}"))?;

    let (report, result) = run_session(
        config.profile,
        name,
        &mut console,
        &mut notify_rx,
        Timings::production(config.timeout),
    )
    .await;

    drop(adv_handle);
    drop(app_handle);
    tokio::time::sleep(UNREGISTER_SETTLE).await;

    match result {
        Ok(()) => {
            say(report.json(None));
            Ok(ExitCode::SUCCESS)
        }
        Err(error) => {
            say(report.json(Some(&error)));
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::sync::Notify;

    fn reply(status: &str, data: &str) -> Reply {
        Reply {
            id: 1,
            status: status.into(),
            data: data.into(),
        }
    }

    fn fast_timings() -> Timings {
        Timings {
            total: Duration::from_secs(2),
            command: Duration::from_secs(1),
            disconnect: Duration::from_millis(200),
            interval: Duration::from_millis(5),
            poll: Duration::from_millis(5),
            settle: Duration::from_millis(5),
            notifications: NOTIFICATIONS,
        }
    }

    struct FakeNotifier {
        sent: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
        stopped: Arc<AtomicBool>,
        stop_signal: Arc<Notify>,
        fail_after: Option<usize>,
    }

    impl FakeNotifier {
        fn new(fail_after: Option<usize>) -> (Self, Arc<std::sync::Mutex<Vec<Vec<u8>>>>) {
            let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Self {
                    sent: sent.clone(),
                    stopped: Arc::new(AtomicBool::new(false)),
                    stop_signal: Arc::new(Notify::new()),
                    fail_after,
                },
                sent,
            )
        }
    }

    impl Notifier for FakeNotifier {
        fn is_stopped(&self) -> bool {
            self.stopped.load(Ordering::SeqCst)
        }

        async fn stopped(&self) {
            if self.is_stopped() {
                return;
            }
            self.stop_signal.notified().await;
        }

        async fn notify(&mut self, value: Vec<u8>) -> Result<()> {
            let mut sent = self.sent.lock().unwrap();
            if self.fail_after.is_some_and(|limit| sent.len() >= limit) {
                self.stopped.store(true, Ordering::SeqCst);
                self.stop_signal.notify_waiters();
                return Err("notification session stopped".into());
            }
            sent.push(value);
            Ok(())
        }
    }

    struct FakeConsole {
        script: VecDeque<(&'static str, Result<Reply>)>,
        seen: Vec<String>,
    }

    impl FakeConsole {
        fn new(entries: impl IntoIterator<Item = (&'static str, Result<Reply>)>) -> Self {
            Self {
                script: entries.into_iter().collect(),
                seen: Vec::new(),
            }
        }
    }

    impl CommandRunner for FakeConsole {
        async fn command(&mut self, line: &str, _timeout: Duration) -> Result<Reply> {
            self.seen.push(line.to_owned());
            let (expected_prefix, answer) = self
                .script
                .pop_front()
                .unwrap_or_else(|| panic!("unexpected command: {line}"));
            assert!(
                line.starts_with(expected_prefix),
                "expected command starting with {expected_prefix:?}, got {line:?}"
            );
            answer
        }
    }

    #[test]
    fn cli_accepts_only_hr_or_csc_and_bounded_timeout() {
        let parse = |words: &[&str]| {
            parse_args(Args {
                words: words.iter().map(|s| (*s).to_owned()).collect(),
            })
        };
        assert_eq!(
            parse(&["hr"]).unwrap(),
            Config {
                profile: Profile::Hr,
                timeout: DEFAULT_TIMEOUT
            }
        );
        assert_eq!(
            parse(&["csc", "--timeout", "12"]).unwrap(),
            Config {
                profile: Profile::Csc,
                timeout: Duration::from_secs(12)
            }
        );
        assert_eq!(
            parse(&["hr", "--timeout", "1"]).unwrap().timeout,
            MIN_TIMEOUT
        );
        assert_eq!(
            parse(&["hr", "--timeout", "999"]).unwrap().timeout,
            MAX_TIMEOUT
        );
        for bad in [
            &[][..],
            &["power"],
            &["HR"],
            &["hr", "csc"],
            &["hr", "--keep"],
            &["hr", "--timeout", "0"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn per_run_names_fit_legacy_primary_advertising_packets() {
        for profile in [Profile::Hr, Profile::Csc] {
            let a = device_name(profile, 0x0001_a2b3);
            let b = device_name(profile, 0x0001_c4d5);
            assert_ne!(a, b);
            assert!(a.is_ascii());
            assert!(!a.contains(char::is_whitespace));
            // 3-byte flags + 4-byte 16-bit service UUID + 2-byte name header + name <= 31 bytes.
            assert!(a.len() <= 22, "{a} is {} bytes", a.len());
            assert!(
                console::check_command(
                    &format!("BLE SENSOR CONNECT {} {a}", profile.command_token()),
                    1
                )
                .is_ok()
            );
        }
    }

    #[test]
    fn synthetic_payloads_match_standard_hr_and_csc_wire_formats() {
        let hr = hr_payload();
        assert_eq!(hr, [0x06, 137]);
        assert!(hr.len() <= 20);

        let frames: Vec<[u8; 5]> = (0..=40).map(csc_payload).collect();
        for pair in frames.windows(2) {
            let prev = pair[0];
            let next = pair[1];
            assert_eq!(prev[0], 0x02);
            assert_eq!(next[0], 0x02);
            let prev_revs = u16::from_le_bytes([prev[1], prev[2]]);
            let next_revs = u16::from_le_bytes([next[1], next[2]]);
            let prev_time = u16::from_le_bytes([prev[3], prev[4]]);
            let next_time = u16::from_le_bytes([next[3], next[4]]);
            let d_revs = u64::from(next_revs.wrapping_sub(prev_revs));
            let d_time = u64::from(next_time.wrapping_sub(prev_time));
            assert_eq!(d_revs, 3);
            assert_eq!(d_time, 2048);
            let tenths = d_revs * 60 * 1024 * 10 / d_time;
            assert_eq!(tenths, 900);
            assert_eq!((tenths + 5) / 10, u64::from(CSC_RPM));
        }
    }

    #[test]
    fn gatt_and_advertisement_expose_only_public_sports_profile() {
        let (tx, _rx) = mpsc::channel(1);
        let app = gatt_application(Profile::Hr, tx);
        assert_eq!(app.services.len(), 1);
        let service = &app.services[0];
        assert_eq!(service.uuid, Uuid::from_u16(0x180d));
        assert!(service.primary);
        assert_eq!(service.characteristics.len(), 1);
        let ch = &service.characteristics[0];
        assert_eq!(ch.uuid, Uuid::from_u16(0x2a37));
        assert!(
            ch.read.is_none() && ch.write.is_none() && !ch.authorize && ch.descriptors.is_empty()
        );
        assert!(ch.notify.as_ref().is_some_and(|n| n.notify && !n.indicate));

        let adv = advertisement(
            Profile::Csc,
            "C606-CSC-1234".into(),
            Duration::from_secs(40),
        );
        assert_eq!(adv.advertisement_type, AdvType::Peripheral);
        assert_eq!(adv.service_uuids, [Uuid::from_u16(0x1816)].into());
        assert_eq!(adv.local_name.as_deref(), Some("C606-CSC-1234"));
        assert_eq!(adv.discoverable, Some(true));
        assert_eq!(adv.timeout, Some(Duration::from_secs(40)));
        assert!(adv.system_includes.is_empty());
    }

    #[tokio::test]
    async fn hr_session_verifies_sensors_and_disconnects_cleanly() {
        let (notifier, sent) = FakeNotifier::new(None);
        let (tx, mut rx) = mpsc::channel(2);
        tx.send(notifier).await.unwrap();
        let mut console = FakeConsole::new([
            (
                "BLE SENSOR CONNECT HR C606-HR-1234",
                Ok(reply(
                    "OK",
                    "sensor=starting profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply(
                    "OK",
                    "sensor=scanning profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply(
                    "OK",
                    "sensor=connected profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply(
                    "OK",
                    "sensor=connected profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "SENSORS",
                Ok(reply(
                    "OK",
                    "pressure=unavailable light=unavailable heart_bpm=137",
                )),
            ),
            (
                "BLE SENSOR DISCONNECT",
                Ok(reply(
                    "OK",
                    "sensor=closing profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply("OK", "sensor=idle profile=HR attempts=1 dropped=0")),
            ),
        ]);

        let (report, result) = run_session(
            Profile::Hr,
            "C606-HR-1234".into(),
            &mut console,
            &mut rx,
            fast_timings(),
        )
        .await;
        result.unwrap();
        assert_eq!(report.notifications_sent, NOTIFICATIONS);
        assert_eq!(report.observed, Some(137));
        assert_eq!(report.observed_from, Some("SENSORS"));
        assert!(report.disconnected);
        assert_eq!(
            sent.lock().unwrap().as_slice(),
            &[[0x06, 137]; NOTIFICATIONS]
        );
        assert!(console.script.is_empty());
    }

    #[tokio::test]
    async fn csc_session_falls_back_to_ride_status_when_sensors_omits_cadence() {
        let (notifier, sent) = FakeNotifier::new(None);
        let (tx, mut rx) = mpsc::channel(2);
        tx.send(notifier).await.unwrap();
        let mut console = FakeConsole::new([
            (
                "BLE SENSOR CONNECT CSC C606-CSC-abcd",
                Ok(reply(
                    "OK",
                    "sensor=starting profile=CSC attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply(
                    "OK",
                    "sensor=connected profile=CSC attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply(
                    "OK",
                    "sensor=connected profile=CSC attempts=1 dropped=0",
                )),
            ),
            (
                "SENSORS",
                Ok(reply("OK", "pressure=unavailable light=unavailable")),
            ),
            (
                "RIDE STATUS",
                Ok(reply("OK", "state=home heart_bpm=- cadence_rpm=90")),
            ),
            (
                "BLE SENSOR DISCONNECT",
                Ok(reply("OK", "sensor=idle profile=CSC attempts=1 dropped=0")),
            ),
        ]);

        let (report, result) = run_session(
            Profile::Csc,
            "C606-CSC-abcd".into(),
            &mut console,
            &mut rx,
            fast_timings(),
        )
        .await;
        result.unwrap();
        assert_eq!(report.observed, Some(90));
        assert_eq!(report.observed_from, Some("RIDE STATUS"));
        assert!(report.disconnected);
        let expected: Vec<Vec<u8>> = (0..NOTIFICATIONS as u16)
            .map(|step| csc_payload(step).to_vec())
            .collect();
        assert_eq!(*sent.lock().unwrap(), expected);
    }

    #[tokio::test]
    async fn wrong_reading_or_midstream_stop_still_disconnects() {
        let (notifier, _) = FakeNotifier::new(None);
        let (tx, mut rx) = mpsc::channel(2);
        tx.send(notifier).await.unwrap();
        let mut console = FakeConsole::new([
            (
                "BLE SENSOR CONNECT HR C606-HR-0001",
                Ok(reply(
                    "OK",
                    "sensor=starting profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply(
                    "OK",
                    "sensor=connected profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply(
                    "OK",
                    "sensor=connected profile=HR attempts=1 dropped=0",
                )),
            ),
            ("SENSORS", Ok(reply("OK", "heart_bpm=72"))),
            (
                "BLE SENSOR DISCONNECT",
                Ok(reply("OK", "sensor=idle profile=HR attempts=1 dropped=0")),
            ),
        ]);
        let (report, result) = run_session(
            Profile::Hr,
            "C606-HR-0001".into(),
            &mut console,
            &mut rx,
            fast_timings(),
        )
        .await;
        assert!(result.unwrap_err().contains("expected 137"));
        assert!(report.disconnected);

        let (notifier, _) = FakeNotifier::new(Some(1));
        let (tx, mut rx) = mpsc::channel(2);
        tx.send(notifier).await.unwrap();
        let mut console = FakeConsole::new([
            (
                "BLE SENSOR CONNECT HR C606-HR-0002",
                Ok(reply(
                    "OK",
                    "sensor=starting profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply(
                    "OK",
                    "sensor=connected profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR DISCONNECT",
                Ok(reply("OK", "sensor=idle profile=HR attempts=1 dropped=0")),
            ),
        ]);
        let (report, result) = run_session(
            Profile::Hr,
            "C606-HR-0002".into(),
            &mut console,
            &mut rx,
            fast_timings(),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(report.notifications_sent, 1);
        assert!(report.disconnected);
    }

    #[tokio::test]
    async fn connect_refusal_skips_disconnect_while_transport_error_still_cleans_up() {
        let (_tx, mut rx) = mpsc::channel::<FakeNotifier>(1);
        let mut busy = FakeConsole::new([(
            "BLE SENSOR CONNECT HR C606-HR-0003",
            Ok(reply(
                "BUSY",
                "sensor=scanning profile=HR attempts=1 dropped=0",
            )),
        )]);
        let (report, result) = run_session(
            Profile::Hr,
            "C606-HR-0003".into(),
            &mut busy,
            &mut rx,
            fast_timings(),
        )
        .await;
        assert!(result.unwrap_err().contains("BUSY"));
        assert!(!report.disconnected);
        assert_eq!(busy.seen.len(), 1);

        let mut lost = FakeConsole::new([
            ("BLE SENSOR CONNECT HR C606-HR-0004", Err("no reply".into())),
            ("BLE SENSOR DISCONNECT", Ok(reply("OK", "sensor=idle"))),
        ]);
        let (report, result) = run_session(
            Profile::Hr,
            "C606-HR-0004".into(),
            &mut lost,
            &mut rx,
            fast_timings(),
        )
        .await;
        assert!(result.unwrap_err().contains("no reply"));
        assert!(report.disconnected);
        assert_eq!(lost.seen.len(), 2);
    }

    #[tokio::test]
    async fn disconnect_failure_combines_with_session_error() {
        let (_tx, mut rx) = mpsc::channel::<FakeNotifier>(1);
        let mut console = FakeConsole::new([
            (
                "BLE SENSOR CONNECT HR C606-HR-0005",
                Ok(reply(
                    "OK",
                    "sensor=starting profile=HR attempts=1 dropped=0",
                )),
            ),
            (
                "BLE SENSOR STATUS",
                Ok(reply("OK", "sensor=failed profile=HR attempts=1 dropped=0")),
            ),
            ("BLE SENSOR DISCONNECT", Err("usb lost".into())),
        ]);
        let (report, result) = run_session(
            Profile::Hr,
            "C606-HR-0005".into(),
            &mut console,
            &mut rx,
            fast_timings(),
        )
        .await;
        let error = result.unwrap_err();
        assert!(error.contains("sensor=failed"));
        assert!(error.contains("usb lost"));
        assert!(!report.disconnected);
    }
}
