//! One USB console owns the pairing window, including the comparison that
//! BlueZ requests while Device1.Pair is pending.

use super::*;
use crate::console::{Console, Reply};
use bluer::agent::{Agent, ReqError, ReqResult};
use tokio::sync::{mpsc, oneshot};

const READY: Duration = Duration::from_secs(5);
const CONFIRM: Duration = Duration::from_secs(3);

pub(super) fn validate(args: &Args, mtu: u16) -> Result<()> {
    if args.words.iter().any(|word| {
        word.starts_with("--address") || matches!(word.as_str(), "--keep" | "--adapters")
    }) {
        return Err("--usb-pair cannot use --address, --address-type, --keep or --adapters".into());
    }
    if mtu < HTTP_MTU {
        return Err(format!(
            "--usb-pair requires a receive MTU of at least {HTTP_MTU}"
        ));
    }
    Ok(())
}

pub(super) async fn run(
    session: &bluer::Session,
    adapter: &Adapter,
    port: &usb::Port,
    http: Http,
    requests: &[Request],
) -> Result<ExitCode> {
    let mut console = Console::open(port, "/dev/null".as_ref())?;
    let mut command = |line: &str, limit| console.command(line, limit);
    // Print only after cleanup so a broken pipe cannot strand a pairing.
    let mut reports = Vec::new();
    let result = exchange(session, adapter, &mut command, http, requests, &mut reports).await;
    let closed = matches!(command("PHONE CLOSE", READY), Ok(reply) if reply.status == "OK");
    for report in reports {
        say(report);
    }
    if !closed {
        return Err("USB PHONE CLOSE failed".into());
    }
    result
}

type Command<'a> = dyn FnMut(&str, Duration) -> Result<Reply> + 'a;

async fn exchange(
    session: &bluer::Session,
    adapter: &Adapter,
    command: &mut Command<'_>,
    http: Http,
    requests: &[Request],
    reports: &mut Vec<Value>,
) -> Result<ExitCode> {
    let address = open_phone(command).await?;
    let peer = discover(adapter, DISCOVERY, Some(address))
        .await
        .map_err(|_| "could not discover the USB peer advertising VANA")?;
    let device = adapter.device(address).map_err(|_| "unknown USB peer")?;
    let (agent, confirmations) = agent(adapter.name(), address);
    let handle = session
        .register_agent(agent)
        .await
        .map_err(|_| "could not register the USB pairing agent")?;
    if !fresh(
        device.address_type().await.ok(),
        device.is_paired().await.ok(),
        bonded(adapter, peer),
        device.is_connected().await.ok(),
    ) {
        return Err("USB pairing requires a fresh, disconnected, unbonded random peer".into());
    }
    let mut owned = false;
    let paired = compare(command, confirmations, device.pair(), &mut owned).await;
    drop(handle);
    let result = async {
        paired?;
        if !device.is_connected().await.unwrap_or(false) {
            return Err("USB peer disconnected after pairing".into());
        }
        let started = Instant::now();
        let channel = open(peer, SecurityLevel::High, PSM, 0, Some(http.mtu))
            .await
            .map_err(|_| "could not open the authenticated L2CAP channel")?;
        if !authenticated(channel.as_ref().security().ok()) {
            return Err("expected an authenticated L2CAP channel with a 16-byte key".into());
        }
        reports.push(
            json!({"found_by": "usb", "numeric_comparison": true, "key_size": 16,
            "connect_ms": started.elapsed().as_millis()}),
        );
        Ok(send(channel, http, requests, |report| reports.push(report)).await)
    }
    .await;
    if owned {
        adapter
            .remove_device(address)
            .await
            .map_err(|_| "could not remove the temporary USB pairing")?;
        reports.push(json!({"left": true, "removed": true}));
    }
    result
}

fn fresh(
    kind: Option<AddressType>,
    paired: Option<bool>,
    bonded: Option<bool>,
    connected: Option<bool>,
) -> bool {
    kind == Some(AddressType::LeRandom)
        && paired == Some(false)
        && bonded == Some(false)
        && connected == Some(false)
}

fn authenticated(security: Option<Security>) -> bool {
    security.is_some_and(|s| s.level >= SecurityLevel::High && s.key_size == 16)
}

async fn open_phone(command: &mut Command<'_>) -> Result<Address> {
    let reply = command("PHONE OPEN", READY).map_err(|_| "USB PHONE OPEN failed")?;
    let reply = match reply.status.as_str() {
        "ACCEPTED" => poll(command, "PHONE PEER", READY).await?,
        "OK" => reply,
        _ => return Err("USB PHONE OPEN refused".into()),
    };
    let raw = reply.data.strip_prefix("peer=").unwrap_or_default();
    if raw.len() != 12 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected a six-octet USB peer".into());
    }
    let bytes: [u8; 6] = unhex(raw).try_into().unwrap();
    if bytes[0] & 0xc0 != 0xc0 || bytes == [0xff; 6] || bytes == [0xc0, 0, 0, 0, 0, 0] {
        return Err("expected a static random USB peer".into());
    }
    Ok(Address::new(bytes))
}

async fn poll(command: &mut Command<'_>, line: &str, limit: Duration) -> Result<Reply> {
    let deadline = Instant::now() + limit;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        // Console errors can include the entire command, including the passkey.
        let reply = command(line, left).map_err(|_| "USB pairing command failed")?;
        match reply.status.as_str() {
            "OK" => return Ok(reply),
            "BUSY" => tokio::time::sleep(Duration::from_millis(50)).await,
            _ => return Err("USB pairing command refused".into()),
        }
    }
    Err("USB pairing command timed out".into())
}

type Confirmation = (u32, oneshot::Sender<()>);

fn agent(adapter: &str, address: Address) -> (Agent, mpsc::Receiver<Confirmation>) {
    let target = (adapter.to_owned(), address);
    let (tx, rx) = mpsc::channel(1);
    let agent = Agent {
        request_confirmation: Some(Box::new(move |request| {
            Box::pin(confirm(
                tx.clone(),
                target.clone(),
                (request.adapter, request.device),
                request.passkey,
            ))
        })),
        ..Default::default()
    };
    (agent, rx)
}

async fn confirm(
    tx: mpsc::Sender<Confirmation>,
    target: (String, Address),
    peer: (String, Address),
    passkey: u32,
) -> ReqResult<()> {
    if peer != target || passkey >= 1_000_000 {
        return Err(ReqError::Rejected);
    }
    let (accept, accepted) = oneshot::channel();
    tx.try_send((passkey, accept))
        .map_err(|_| ReqError::Rejected)?;
    accepted.await.map_err(|_| ReqError::Rejected)
}

async fn compare(
    command: &mut Command<'_>,
    mut confirmations: mpsc::Receiver<Confirmation>,
    pairing: impl Future<Output = bluer::Result<()>>,
    owned: &mut bool,
) -> Result<()> {
    let mut pairing = std::pin::pin!(within(PAIR, "pairing", pairing));
    tokio::select! {
        result = &mut pairing => {
            result?.map_err(|_| "BlueZ pairing failed before Numeric Comparison")?;
            *owned = true;
            Err("BlueZ paired without Numeric Comparison".into())
        }
        Some((passkey, accept)) = confirmations.recv() => {
            confirmations.close();
            *owned = true;
            poll(command, &format!("PHONE CONFIRM {passkey:06}"), CONFIRM).await?;
            accept.send(()).map_err(|_| "BlueZ cancelled Numeric Comparison")?;
            pairing.await?.map_err(|_| "BlueZ pairing failed after Numeric Comparison".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESS: Address = Address::new([0xc1, 2, 3, 4, 5, 6]);

    fn reply(status: &str, data: &str) -> Reply {
        Reply {
            id: 1,
            status: status.into(),
            data: data.into(),
        }
    }

    #[test]
    fn usb_owns_peer_selection_and_cleanup() {
        let args = |word: &str| Args {
            words: vec![word.into()],
        };
        assert!(validate(&args("GET"), 512).is_ok());
        assert!(validate(&args("GET"), 511).is_err());
        for flag in [
            "--keep",
            "--address",
            "--address=other",
            "--address-type=random",
            "--adapters",
        ] {
            assert!(validate(&args(flag), 512).is_err());
        }
        let (agent, _) = agent("hci0", ADDRESS);
        assert!(!agent.request_default);
        assert!(agent.request_confirmation.is_some());
        assert!(agent.authorize_service.is_none() && agent.request_authorization.is_none());
    }

    #[tokio::test]
    async fn usb_reports_one_static_random_peer_in_display_order() {
        let data = "peer=c10203040506";
        assert_eq!(
            open_phone(&mut |_, _| Ok(reply("OK", data))).await.unwrap(),
            ADDRESS
        );
        let mut steps = [
            ("PHONE OPEN", "ACCEPTED", ""),
            ("PHONE PEER", "BUSY", ""),
            ("PHONE PEER", "OK", data),
        ]
        .into_iter();
        let peer = open_phone(&mut |command, _| {
            let (expected, status, data) = steps.next().unwrap();
            assert_eq!(command, expected);
            Ok(reply(status, data))
        })
        .await
        .unwrap();
        assert_eq!(peer, ADDRESS);
        for invalid in [
            "peer=010203040506",
            "peer=ffffffffffff",
            "peer=c00000000000",
            "peer=c10203",
            "peer=c102030405gg",
            "peer=c10203040506 extra",
        ] {
            let error = open_phone(&mut |_, _| Ok(reply("OK", invalid)))
                .await
                .unwrap_err();
            assert!(!error.contains(invalid));
        }
    }

    #[test]
    fn refuse_existing_or_unknown_bonds_and_weak_channels() {
        let random = Some(AddressType::LeRandom);
        let no = Some(false);
        assert!(fresh(random, no, no, no));
        assert!(!fresh(Some(AddressType::LePublic), no, no, no));
        for unsafe_value in [None, Some(true)] {
            assert!(!fresh(random, unsafe_value, no, no));
            assert!(!fresh(random, no, unsafe_value, no));
            assert!(!fresh(random, no, no, unsafe_value));
        }
        let secure = Security {
            level: SecurityLevel::High,
            key_size: 16,
        };
        assert!(authenticated(Some(secure)));
        assert!(!authenticated(None));
        assert!(!authenticated(Some(Security {
            key_size: 15,
            ..secure
        })));
        assert!(!authenticated(Some(Security {
            level: SecurityLevel::Medium,
            ..secure
        })));
    }

    #[tokio::test]
    async fn only_the_usb_peer_can_request_one_numeric_comparison() {
        let (tx, rx) = mpsc::channel(1);
        let target = ("hci0".to_owned(), ADDRESS);
        for (peer, key) in [
            (("hci1".into(), ADDRESS), 7),
            (("hci0".into(), Address::any()), 7),
            (target.clone(), 1_000_000),
        ] {
            assert_eq!(
                confirm(tx.clone(), target.clone(), peer, key).await,
                Err(ReqError::Rejected)
            );
        }
        let mut steps = ["BUSY", "OK"].into_iter();
        let mut owned = false;
        compare(
            &mut |line, _| {
                assert_eq!(line, "PHONE CONFIRM 000007");
                Ok(reply(steps.next().unwrap(), ""))
            },
            rx,
            async {
                confirm(tx.clone(), target.clone(), target.clone(), 7)
                    .await
                    .unwrap();
                assert_eq!(
                    confirm(tx, target.clone(), target, 7).await,
                    Err(ReqError::Rejected)
                );
                Ok(())
            },
            &mut owned,
        )
        .await
        .unwrap();
        assert!(owned);
        assert!(steps.next().is_none());
    }

    #[tokio::test]
    async fn refused_or_missing_confirmation_never_opens_http() {
        for response in [Ok(reply("ERROR", "")), Err("PHONE CONFIRM 000007".into())] {
            let (tx, rx) = mpsc::channel(1);
            let (accept, accepted) = oneshot::channel();
            tx.try_send((7, accept)).unwrap();
            let mut owned = false;
            let error = compare(
                &mut |_, _| response.clone(),
                rx,
                std::future::pending(),
                &mut owned,
            )
            .await
            .unwrap_err();
            assert!(!error.contains("000007"));
            assert!(accepted.await.is_err());
            assert!(owned);
        }
        for success in [true, false] {
            let (_, rx) = mpsc::channel(1);
            let mut owned = false;
            let pair = async {
                if success {
                    Ok(())
                } else {
                    Err(bluer::Error {
                        kind: bluer::ErrorKind::AlreadyExists,
                        message: "private".into(),
                    })
                }
            };
            let error = compare(&mut |_, _| panic!(), rx, pair, &mut owned)
                .await
                .unwrap_err();
            assert!(!error.contains("private"));
            assert_eq!(owned, success, "only remove a pairing we created");
        }
    }
}
