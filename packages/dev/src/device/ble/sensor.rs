use super::*;
use crate::console::{self, Console, Reply};
use bluer::UuidExt as _;
use bluer::adv::Advertisement;
use bluer::gatt::local::{
    Application, Characteristic, CharacteristicNotifier, CharacteristicNotify,
    CharacteristicNotifyMethod, CharacteristicRead, Service,
};
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until};

const POLL: Duration = Duration::from_millis(100);
const STATUS: &str = "BLE SENSOR STATUS";
const DISCONNECT: &str = "BLE SENSOR DISCONNECT";

struct Profile {
    token: &'static str,
    service: u16,
    measurement: u16,
    field: &'static str,
    samples: &'static [Sample],
}

struct Sample {
    at_s: u64,
    payload: &'static [u8],
    expected: Option<u8>,
}

const HR: Profile = Profile {
    token: "HR",
    service: 0x180d,
    measurement: 0x2a37,
    field: "heart_bpm",
    samples: &[
        Sample {
            at_s: 0,
            payload: &[6, 136],
            expected: Some(136),
        },
        Sample {
            at_s: 1,
            payload: &[6, 137],
            expected: Some(137),
        },
    ],
};

const CSC: Profile = Profile {
    token: "CSC",
    service: 0x1816,
    measurement: 0x2a5b,
    field: "cadence_rpm",
    // Crank-only CSC, cumulative revolutions and event time in 1/1024 s.
    samples: &[
        Sample {
            at_s: 0,
            payload: &[2, 0, 0, 0, 0],
            expected: None,
        },
        Sample {
            at_s: 1,
            payload: &[2, 1, 0, 0, 4],
            expected: Some(60),
        },
        Sample {
            at_s: 3,
            payload: &[2, 4, 0, 0, 12],
            expected: Some(90),
        },
    ],
};

pub(super) async fn run(
    mut args: Args,
    paths: &Paths,
    lock: &usb::DeviceLock,
    port: Option<&str>,
) -> Result<ExitCode> {
    let limit = args
        .seconds("timeout")?
        .unwrap_or(Duration::from_secs(30))
        .clamp(Duration::from_secs(5), Duration::from_secs(120));
    let battery = args
        .take_value("battery")?
        .as_deref()
        .map(sensor_charge)
        .transpose()?;
    let words = args.rest()?;
    let profile = match words.as_slice() {
        [kind] if kind == "hr" => &HR,
        [kind] if kind == "csc" => &CSC,
        _ => return Err("usage: cargo dev ble-sensor hr|csc [--battery PCT] [--timeout S]".into()),
    };
    let port = lock
        .port(port, paths)
        .map_err(|_| "cannot select the USB port")?;
    // Keep the single-threaded D-Bus runtime responsive during blocking USB reads.
    tokio::task::spawn_blocking(move || {
        let mut report = json!({
            "profile": words[0],
            "service": format!("{:04x}", profile.service),
            "characteristic": format!("{:04x}", profile.measurement),
            "notifications_sent": 0, "disconnected": false,
        });
        let result = tokio::runtime::Handle::current().block_on(fixture(
            &port,
            profile,
            battery,
            limit,
            &mut report,
        ));
        report["passed"] = json!(result.is_ok());
        if let Err(error) = &result {
            report["error"] = json!(error);
        }
        say(report);
        result.map(|()| ExitCode::SUCCESS)
    })
    .await
    .map_err(|_| "sensor worker failed")?
}

async fn fixture(
    port: &usb::Port,
    profile: &Profile,
    battery: Option<u8>,
    limit: Duration,
    report: &mut Value,
) -> Result<()> {
    let mut console =
        Console::open(port, "/dev/null".as_ref()).map_err(|_| "cannot open the USB console")?;
    let session = bluer::Session::new()
        .await
        .map_err(|_| "BlueZ unavailable")?;
    let adapter = session
        .default_adapter()
        .await
        .map_err(|_| "no Bluetooth adapter")?;
    if !adapter
        .is_powered()
        .await
        .map_err(|_| "cannot read adapter power")?
    {
        return Err("Bluetooth adapter is powered off".to_owned());
    }
    let name = format!("C606-{}-{:08x}", profile.token, console::random_u32());
    let (tx, rx) = mpsc::channel(1);
    let mut app = application(profile, tx);
    if let Some(percent) = battery {
        app.services.push(battery_service(percent));
    }
    let _app = adapter
        .serve_gatt_application(app)
        .await
        .map_err(|_| "cannot register the sensor service")?;
    let _adv = adapter
        .advertise(Advertisement {
            service_uuids: [Uuid::from_u16(profile.service)].into(),
            local_name: Some(name.clone()),
            discoverable: Some(true),
            timeout: Some(limit),
            ..Default::default()
        })
        .await
        .map_err(|_| "cannot advertise the sensor")?;

    let mut command = |line: &str| console.command(line, Duration::from_secs(2));
    check(profile, &name, &mut command, rx, battery, limit, report).await
}

fn sensor_charge(level: &str) -> Result<u8> {
    level
        .parse::<u8>()
        .ok()
        .filter(|&n| n <= 100)
        .ok_or_else(|| "--battery expects a percentage from 0 to 100".into())
}

fn battery_service(percent: u8) -> Service {
    Service {
        uuid: Uuid::from_u16(0x180f),
        primary: true,
        characteristics: vec![Characteristic {
            uuid: Uuid::from_u16(0x2a19),
            read: Some(CharacteristicRead {
                read: true,
                fun: Box::new(move |req| {
                    let bytes = [percent].get(usize::from(req.offset)..).map(<[u8]>::to_vec);
                    Box::pin(
                        async move { bytes.ok_or(bluer::gatt::local::ReqError::InvalidOffset) },
                    )
                }),
                ..Default::default()
            }),
            ..Default::default()
        }],
        ..Default::default()
    }
}

async fn wait_battery(command: &mut Command<'_>, profile: &Profile, expected: u8) -> Result<()> {
    loop {
        let reply = command(STATUS).map_err(|_| "USB sensor status failed")?;
        let fields = reply.fields();
        if status(Ok(reply), profile)? != State::Connected {
            return Err("sensor disconnected before the battery read".into());
        }
        if let Some(raw) = fields.get("battery_percent") {
            if raw.parse() != Ok(expected) {
                return Err("sensor returned a different battery level".into());
            }
            return Ok(());
        }
        sleep(POLL).await;
    }
}

fn application(profile: &Profile, tx: mpsc::Sender<CharacteristicNotifier>) -> Application {
    let notify = CharacteristicNotify {
        notify: true,
        method: CharacteristicNotifyMethod::Fun(Box::new(move |notifier| {
            let _ = tx.try_send(notifier);
            Box::pin(async {})
        })),
        ..Default::default()
    };
    Application {
        services: vec![Service {
            uuid: Uuid::from_u16(profile.service),
            primary: true,
            characteristics: vec![Characteristic {
                uuid: Uuid::from_u16(profile.measurement),
                notify: Some(notify),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

type Command<'a> = dyn FnMut(&str) -> Result<Reply> + 'a;

#[derive(PartialEq)]
enum State {
    Inactive,
    Pending,
    Connected,
}

fn status(reply: Result<Reply>, profile: &Profile) -> Result<State> {
    let reply = reply.map_err(|_| "USB sensor status failed")?;
    if reply.status != "OK" {
        return Err("BLE SENSOR STATUS refused".into());
    }
    let fields = reply.fields();
    match fields.get("sensor").map(String::as_str) {
        Some("idle" | "failed") => Ok(State::Inactive),
        _ if fields.get("profile").map(String::as_str) != Some(profile.token) => {
            Err("sensor profile missing or changed".into())
        }
        Some("connected") => Ok(State::Connected),
        Some("starting" | "scanning" | "connecting" | "discovering" | "retry" | "closing") => {
            Ok(State::Pending)
        }
        _ => Err("unknown sensor state".into()),
    }
}

async fn check(
    profile: &Profile,
    name: &str,
    command: &mut Command<'_>,
    mut rx: mpsc::Receiver<CharacteristicNotifier>,
    battery: Option<u8>,
    limit: Duration,
    report: &mut Value,
) -> Result<()> {
    if status(command(STATUS), profile)? != State::Inactive {
        return Err("a sensor session is already active".into());
    }
    let connect = command(&format!("BLE SENSOR CONNECT {} {name}", profile.token));
    let result = match connect {
        Ok(reply) if reply.status != "OK" => return Err("BLE SENSOR CONNECT refused".into()),
        Err(_) => Err("USB sensor connect reply lost".into()),
        Ok(_) => within(limit, "sensor check", async {
            loop {
                match status(command(STATUS), profile)? {
                    State::Connected => break,
                    State::Pending => sleep(POLL).await,
                    State::Inactive => return Err("sensor subscription failed".into()),
                }
            }
            let mut notifier = rx.recv().await.ok_or("notification channel closed")?;
            let mut readings = Vec::new();
            let start = tokio::time::Instant::now();
            for (i, sample) in profile.samples.iter().enumerate() {
                sleep_until(start + Duration::from_secs(sample.at_s)).await;
                notifier
                    .notify(sample.payload.to_vec())
                    .await
                    .map_err(|_| "sensor notification failed")?;
                report["notifications_sent"] = json!(i + 1);
                if let Some(value) = sample.expected {
                    report["expected"] = json!({"field": profile.field, "value": value});
                    wait_reading(command, profile, value).await?;
                    readings.push(value);
                    report["readings"] = json!(readings);
                    report["observed"] = json!(value);
                    report["observed_from"] = json!("RIDE STATUS");
                }
            }
            if let Some(percent) = battery {
                wait_battery(command, profile, percent).await?;
                report["battery_percent"] = json!(percent);
            }
            if notifier.is_stopped() || status(command(STATUS), profile)? != State::Connected {
                return Err("sensor subscription lost".into());
            }
            Ok(())
        })
        .await
        .flatten(),
    };
    let cleanup = within(LEAVE, "sensor disconnect", disconnect(command, profile))
        .await
        .flatten();
    report["disconnected"] = json!(cleanup.is_ok());
    match (result, cleanup) {
        (Err(error), Err(reason)) => Err(format!("{error}; {reason}")),
        (work, cleanup) => work.and(cleanup),
    }
}

async fn wait_reading(command: &mut Command<'_>, profile: &Profile, expected: u8) -> Result<()> {
    loop {
        let reply = command("RIDE STATUS").map_err(|_| "USB ride status failed")?;
        if reply.status != "OK" {
            return Err("RIDE STATUS refused".into());
        }
        let fields = reply.fields();
        let raw = fields.get(profile.field).ok_or("missing ride reading")?;
        if raw.parse() == Ok(expected) {
            return Ok(());
        }
        if status(command(STATUS), profile)? != State::Connected {
            return Err("sensor stopped before the reading changed".into());
        }
        sleep(POLL).await;
    }
}

async fn disconnect(command: &mut Command<'_>, profile: &Profile) -> Result<()> {
    let mut sent = false;
    loop {
        let Ok(reply) = command(STATUS) else {
            sleep(POLL).await;
            continue;
        };
        if status(Ok(reply), profile)? == State::Inactive {
            return Ok(());
        }
        if sent {
            sleep(POLL).await;
            continue;
        }
        sent = true;
        if let Ok(reply) = command(DISCONNECT) {
            if reply.status != "OK" {
                return Err("BLE SENSOR DISCONNECT refused".into());
            }
            if reply.fields().get("sensor").is_some_and(|s| s == "idle") {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_is_a_single_public_readable_percent() {
        for pct in [0, 4, 17, 100] {
            assert_eq!(sensor_charge(&pct.to_string()), Ok(pct));
            let svc = battery_service(pct);
            assert!(svc.primary);
            assert_eq!(svc.uuid, Uuid::from_u16(0x180f));
            let [item] = &svc.characteristics[..] else {
                panic!("expected only Battery Level")
            };
            assert_eq!(item.uuid, Uuid::from_u16(0x2a19));
            assert!(
                item.read
                    .as_ref()
                    .is_some_and(|r| r.read && !r.encrypt_read)
            );
            assert!(item.notify.is_none() && item.write.is_none());
        }
        for bad in ["", "-1", "101", "256", "5.5"] {
            assert!(sensor_charge(bad).is_err());
        }
    }

    #[tokio::test]
    async fn battery_follows_subscription_and_never_uses_another_profile() {
        let mut replies = [ACTIVE, "sensor=connected profile=HR battery_percent=0"].into_iter();
        wait_battery(
            &mut |cmd| {
                assert_eq!(cmd, STATUS);
                reply(replies.next().unwrap())
            },
            &HR,
            0,
        )
        .await
        .unwrap();
        for bad in [
            "sensor=connected profile=CSC battery_percent=0",
            "sensor=connected profile=HR battery_percent=15",
            "sensor=idle battery_percent=0",
        ] {
            assert!(wait_battery(&mut |_| reply(bad), &HR, 0).await.is_err());
        }
    }

    #[test]
    fn packets_encode_both_readings_at_the_scheduled_times() {
        assert_eq!(HR.samples.len(), 2);
        for (sample, bpm) in HR.samples.iter().zip([136, 137]) {
            assert_eq!(sample.payload, [6, bpm]);
            assert_eq!(sample.expected, Some(bpm));
        }
        let mut rpm = Vec::new();
        for pair in CSC.samples.windows(2) {
            let crank = |s: &Sample| {
                let &[2, a, b, c, d] = s.payload else {
                    panic!("expected crank only")
                };
                (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]))
            };
            let (before, start) = crank(&pair[0]);
            let (after, end) = crank(&pair[1]);
            assert_eq!(u64::from(end - start), 1024 * (pair[1].at_s - pair[0].at_s));
            let rate = 60 * u32::from(after - before) * 1024 / u32::from(end - start);
            assert_eq!(pair[1].expected.map(u32::from), Some(rate));
            rpm.push(rate);
        }
        assert_eq!(rpm, [60, 90]);
    }

    fn reply(data: &str) -> Result<Reply> {
        if data == "lost" {
            return Err("private USB path".into());
        }
        let status = if data == "busy" { "BUSY" } else { "OK" };
        Ok(Reply {
            id: 1,
            status: status.into(),
            data: data.into(),
        })
    }

    const CONNECT: &str = "BLE SENSOR CONNECT HR Test";
    const ACTIVE: &str = "sensor=connected profile=HR";
    const IDLE: &str = "sensor=idle";

    async fn failed_check(script: &[(&str, &str)]) {
        let mut steps = script.iter();
        let mut command = |line: &str| {
            let &(expected, data) = steps.next().expect("unexpected USB command");
            assert_eq!(line, expected);
            reply(data)
        };
        let (_tx, rx) = mpsc::channel(1);
        let limit = Duration::from_millis(5);
        let error = check(&HR, "Test", &mut command, rx, None, limit, &mut json!({}))
            .await
            .unwrap_err();
        assert!(!error.contains("private"));
        assert!(steps.next().is_none());
    }

    #[tokio::test]
    async fn no_disconnect_for_existing_refused_or_replaced_session() {
        failed_check(&[(STATUS, ACTIVE)]).await;
        failed_check(&[(STATUS, IDLE), (CONNECT, "busy")]).await;
        failed_check(&[
            (STATUS, IDLE),
            (CONNECT, "lost"),
            (STATUS, "sensor=scanning profile=CSC"),
        ])
        .await;
    }

    #[tokio::test]
    async fn timeout_and_lost_replies_still_release_our_session_once() {
        failed_check(&[
            (STATUS, IDLE),
            (CONNECT, "lost"),
            (STATUS, "sensor=scanning profile=HR"),
            (DISCONNECT, IDLE),
        ])
        .await;
        failed_check(&[
            (STATUS, IDLE),
            (CONNECT, "sensor=starting"),
            (STATUS, ACTIVE),
            (STATUS, ACTIVE),
            (DISCONNECT, "lost"),
            (STATUS, IDLE),
        ])
        .await;
    }

    #[tokio::test]
    async fn stale_or_unrelated_reading_does_not_pass() {
        let mut command = |line: &str| match line {
            "RIDE STATUS" => reply("heart_bpm=136 cadence_rpm=137 private=ride"),
            STATUS => reply(IDLE),
            _ => panic!("unexpected command"),
        };
        wait_reading(&mut command, &HR, 136).await.unwrap();
        let error = wait_reading(&mut command, &HR, 137).await.unwrap_err();
        assert!(!error.contains("private"));
    }
}
