use super::*;
use crate::console::{Console, Reply};
use bluer::ErrorKind;
use bluer::agent::{Agent, ReqError, ReqResult};
use tokio::sync::{mpsc, oneshot};

const READY: Duration = Duration::from_secs(5);
const CONFIRM: Duration = Duration::from_secs(3);

pub(super) enum Mode {
    Http(Offer, Vec<Request>),
    Companion(Offer),
}

#[derive(Clone, Copy)]
pub(super) enum Offer {
    Ram,
    Card,
    Recent,
    Library,
    Saved(u32, u32),
}

fn saved(id: &str) -> Option<Offer> {
    let (slot, ride) = id.strip_prefix('b')?.split_once('-')?;
    let slot: u32 = slot.parse().ok()?;
    let ride: u32 = ride.parse().ok()?;
    (ride != 0 && id == format!("b{slot}-{ride}")).then_some(Offer::Saved(slot, ride))
}

#[derive(Default)]
struct Window {
    close: bool,
    remove: Option<Address>,
    reports: Vec<Value>,
}

pub(super) fn mode(args: &Args, http: &Http, companion: bool) -> Result<Mode> {
    if http.mtu < 23 {
        return Err("--usb-pair requires a receive MTU of at least 23".into());
    }
    if companion {
        if http.whole {
            return Err("--companion takes requests only on stdin".into());
        }
        return match args.words.as_slice() {
            [] => Ok(Mode::Companion(Offer::Ram)),
            [flag] if flag == "--library" => Ok(Mode::Companion(Offer::Library)),
            [flag] if flag == "--card" => Ok(Mode::Companion(Offer::Card)),
            [flag, id] if flag == "--card" && id == "recent" => Ok(Mode::Companion(Offer::Recent)),
            [flag, id] if flag == "--card" => saved(id)
                .map(Mode::Companion)
                .ok_or_else(|| "expected recent or a card activity id b<slot>-<ride>".into()),
            _ => Err("--companion accepts only --library or --card [recent|id]".into()),
        };
    }
    let (offer, words) = match args.words.split_first() {
        Some((flag, rest)) if flag == "--library" => (Offer::Library, rest),
        Some((flag, rest)) if flag == "--card" => (Offer::Card, rest),
        _ => (Offer::Ram, args.words.as_slice()),
    };
    if words.iter().any(|word| word.starts_with("--")) {
        return Err("unsupported --usb-pair option".into());
    }
    requests(words).map(|requests| Mode::Http(offer, requests))
}

pub(super) async fn run(
    session: &bluer::Session,
    adapter: &Adapter,
    port: &usb::Port,
    http: Http,
    mode: Mode,
) -> Result<ExitCode> {
    let mut console = Console::open(port, "/dev/null".as_ref())?;
    let mut command = |line: &str, limit| console.command(line, limit);
    let companion = matches!(mode, Mode::Companion(_));
    let mut window = Window::default();
    let work = exchange(session, adapter, &mut command, http, mode, &mut window);
    let mut result = if companion {
        within(Duration::from_secs(235), "companion sync", work)
            .await
            .flatten()
    } else {
        work.await
    };
    if let Some(address) = window.remove {
        if !removed(adapter.remove_device(address).await) {
            result = cleanup_error(result, "could not remove the temporary USB pairing");
        } else if !companion {
            window.reports.push(json!({"left": true, "removed": true}));
        }
    }
    if window.close && !matches!(command("PHONE CLOSE", READY), Ok(reply) if reply.status == "OK") {
        result = cleanup_error(result, "USB PHONE CLOSE failed");
    }
    for report in window.reports {
        say(report);
    }
    result
}

fn cleanup_error(result: Result<ExitCode>, reason: &str) -> Result<ExitCode> {
    Err(match result {
        Err(original) => format!("{original}; {reason}"),
        Ok(_) => reason.into(),
    })
}

fn removed(result: bluer::Result<()>) -> bool {
    result.is_ok() || result.is_err_and(|e| e.kind == ErrorKind::DoesNotExist)
}

type Command<'a> = dyn FnMut(&str, Duration) -> Result<Reply> + 'a;

async fn exchange(
    session: &bluer::Session,
    adapter: &Adapter,
    command: &mut Command<'_>,
    http: Http,
    mode: Mode,
    window: &mut Window,
) -> Result<ExitCode> {
    let offer = match mode {
        Mode::Companion(offer) | Mode::Http(offer, _) => offer,
    };
    let address = open_phone(command, &mut window.close, offer).await?;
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
    compare(
        command,
        confirmations,
        device.pair(),
        address,
        &mut window.remove,
    )
    .await?;
    drop(handle);
    if !device.is_connected().await.unwrap_or(false) {
        return Err("USB peer disconnected after pairing".into());
    }
    let Mode::Http(_, requests) = mode else {
        return companion::run(&device, peer, http).await;
    };
    let started = Instant::now();
    let channel = channel(peer, http.mtu).await?;
    window.reports.push(
        json!({"found_by": "usb", "numeric_comparison": true, "key_size": 16,
        "connect_ms": started.elapsed().as_millis()}),
    );
    Ok(send(channel, http, &requests, |report| {
        window.reports.push(report)
    })
    .await)
}

pub(super) async fn channel(peer: Peer, mtu: u16) -> Result<SeqPacket> {
    let channel = open(peer, SecurityLevel::High, PSM, 0, Some(mtu))
        .await
        .map_err(|_| "could not open the authenticated L2CAP channel")?;
    if !authenticated(channel.as_ref().security().ok()) {
        return Err("expected an authenticated L2CAP channel with a 16-byte key".into());
    }
    Ok(channel)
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

async fn open_phone(command: &mut Command<'_>, close: &mut bool, offer: Offer) -> Result<Address> {
    *close = true;
    let begin = match offer {
        Offer::Ram => "PHONE OPEN",
        Offer::Card => "PHONE OPEN CARD",
        Offer::Recent => "PHONE OPEN CARD RECENT",
        Offer::Library => "PHONE OPEN LIBRARY",
        Offer::Saved(slot, ride) => &format!("PHONE OPEN CARD b{slot}-{ride}"),
    };
    let reply = command(begin, READY).map_err(|_| "USB PHONE OPEN failed")?;
    let reply = match reply.status.as_str() {
        "ACCEPTED" => poll(command, "PHONE PEER", READY).await?,
        "OK" => reply,
        _ => {
            *close = false;
            return Err("USB PHONE OPEN refused".into());
        }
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
    address: Address,
    remove: &mut Option<Address>,
) -> Result<()> {
    // Dropping Device::pair on timeout asks BlueZ to cancel the pairing.
    *remove = Some(address);
    let mut pairing = std::pin::pin!(within(PAIR, "pairing", pairing));
    let (confirmed, result) = tokio::select! {
        result = &mut pairing => (false, result),
        Some((passkey, accept)) = confirmations.recv() => {
            confirmations.close();
            poll(command, &format!("PHONE CONFIRM {passkey:06}"), CONFIRM).await?;
            accept.send(()).map_err(|_| "BlueZ cancelled Numeric Comparison")?;
            (true, pairing.await)
        }
    };
    if let Err(error) = result? {
        if matches!(error.kind, ErrorKind::AlreadyExists | ErrorKind::InProgress)
            || (!confirmed && error.kind != ErrorKind::AuthenticationTimeout)
        {
            *remove = None;
        }
        return Err(pairing_failure(error.kind, confirmed));
    }
    if !confirmed {
        return Err("BlueZ paired without Numeric Comparison".into());
    }
    Ok(())
}

// BlueZ messages and some ErrorKind variants include the device address.
fn pairing_failure(kind: ErrorKind, confirmed: bool) -> String {
    let stage = if confirmed { "after" } else { "before" };
    let reason = match kind {
        ErrorKind::AuthenticationCanceled => "authentication canceled",
        ErrorKind::AuthenticationFailed => "authentication failed",
        ErrorKind::AuthenticationRejected => "authentication rejected",
        ErrorKind::AuthenticationTimeout => "authentication timed out",
        ErrorKind::ConnectionAttemptFailed => "connection failed",
        ErrorKind::AlreadyExists => "already paired",
        ErrorKind::InProgress => "pairing already in progress",
        ErrorKind::NotReady => "adapter not ready",
        _ => "no further detail",
    };
    format!("BlueZ pairing failed {stage} Numeric Comparison ({reason})")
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
        let parse = |words: &[&str], mtu, companion| {
            let args = Args {
                words: words.iter().map(|s| s.to_string()).collect(),
            };
            let http = Http {
                piece: 48,
                mtu,
                reply: READY,
                whole: false,
            };
            mode(&args, &http, companion)
        };
        assert!(matches!(
            parse(&["GET", "/"], 23, false),
            Ok(Mode::Http(Offer::Ram, _))
        ));
        assert!(matches!(
            parse(&["--library", "GET", "/api/activities"], 23, false),
            Ok(Mode::Http(Offer::Library, _))
        ));
        assert!(matches!(
            parse(&["--library"], 23, true),
            Ok(Mode::Companion(Offer::Library))
        ));
        assert!(parse(&["--library", "--card"], 23, true).is_err());
        let dir = std::env::temp_dir().join(format!("usb-pair-card-{}", crate::nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let workout = dir.join("today.vw");
        std::fs::write(&workout, b"VW02workout").unwrap();
        let at_workout = format!("@{}", workout.display());
        let Ok(Mode::Http(Offer::Card, plan_requests)) = parse(
            &[
                "--card",
                "GET",
                "/api/course",
                "PUT",
                "/api/workouts",
                &at_workout,
                "GET",
                "/api/workouts",
            ],
            23,
            false,
        ) else {
            panic!("expected --usb-pair --card HTTP requests to select Offer::Card");
        };
        assert_eq!(
            plan_requests,
            [
                ("GET".into(), "/api/course".into(), vec![]),
                (
                    "PUT".into(),
                    "/api/workouts".into(),
                    b"VW02workout".to_vec()
                ),
                ("GET".into(), "/api/workouts".into(), vec![]),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(matches!(
            parse(&[], 23, true),
            Ok(Mode::Companion(Offer::Ram))
        ));
        assert!(matches!(
            parse(&["--card"], 23, true),
            Ok(Mode::Companion(Offer::Card))
        ));
        assert!(matches!(
            parse(&["--card", "recent"], 23, true),
            Ok(Mode::Companion(Offer::Recent))
        ));
        assert!(matches!(
            parse(&["--card", "b7-3"], 23, true),
            Ok(Mode::Companion(Offer::Saved(7, 3)))
        ));
        for id in [
            "b7-0",
            "b07-3",
            "recent\nRESTART",
            "b7-3\nRESTART",
            "i7-3",
            "b4294967296-3",
            "",
        ] {
            assert!(parse(&["--card", id], 512, true).is_err());
        }
        for bad in [
            &["--card"][..],
            &["--library"],
            &["--library", "--card", "GET", "/"],
            &["--card", "--card", "GET", "/"],
            &["--card=recent", "GET", "/"],
            &["--card=b7-3", "GET", "/"],
            &["--card=", "GET", "/"],
            &["--card", "recent", "GET", "/"],
            &["--card", "b7-3", "GET", "/"],
            &["GET", "--card", "/"],
            &["GET", "/", "--card"],
            &["PUT", "/api/course", "--card"],
            &["--card", "--keep", "GET", "/"],
        ] {
            assert!(parse(bad, 23, false).is_err(), "should reject {bad:?}");
        }
        assert!(parse(&["--card", "GET", "/"], 22, false).is_err());
        assert!(parse(&["--card", "--card"], 23, true).is_err());
        assert!(parse(&[], 22, true).is_err());
        assert!(parse(&["GET", "/"], 512, true).is_err());
        for flag in [
            "--keep",
            "--address",
            "--address=other",
            "--address-type=random",
            "--adapters",
        ] {
            assert!(parse(&[flag, "GET", "/"], 512, false).is_err());
            assert!(parse(&[flag], 512, true).is_err());
        }
        let (agent, _) = agent("hci0", ADDRESS);
        assert!(!agent.request_default);
        assert!(agent.request_confirmation.is_some());
        assert!(agent.authorize_service.is_none() && agent.request_authorization.is_none());
    }

    #[tokio::test]
    async fn usb_reports_one_static_random_peer_in_display_order() {
        let data = "peer=c10203040506";
        let mut close = false;
        for (offer, expected) in [
            (Offer::Card, "PHONE OPEN CARD"),
            (Offer::Recent, "PHONE OPEN CARD RECENT"),
            (Offer::Library, "PHONE OPEN LIBRARY"),
            (Offer::Saved(7, 3), "PHONE OPEN CARD b7-3"),
        ] {
            let peer = open_phone(
                &mut |line, _| {
                    assert_eq!(line, expected);
                    Ok(reply("OK", data))
                },
                &mut close,
                offer,
            )
            .await
            .unwrap();
            assert_eq!(peer, ADDRESS);
            assert!(close);
        }
        let mut steps = [
            ("PHONE OPEN", "ACCEPTED", ""),
            ("PHONE PEER", "BUSY", ""),
            ("PHONE PEER", "OK", data),
        ]
        .into_iter();
        let peer = open_phone(
            &mut |command, _| {
                let (expected, status, data) = steps.next().unwrap();
                assert_eq!(command, expected);
                Ok(reply(status, data))
            },
            &mut close,
            Offer::Ram,
        )
        .await
        .unwrap();
        assert_eq!(peer, ADDRESS);
        assert!(close);
        for invalid in [
            "peer=010203040506",
            "peer=ffffffffffff",
            "peer=c00000000000",
            "peer=c10203",
            "peer=c102030405gg",
            "peer=c10203040506 extra",
        ] {
            let error = open_phone(&mut |_, _| Ok(reply("OK", invalid)), &mut close, Offer::Ram)
                .await
                .unwrap_err();
            assert!(close);
            assert!(!error.contains(invalid));
        }
    }

    #[tokio::test]
    async fn only_an_explicit_open_refusal_rules_out_close() {
        for status in ["BUSY", "UNKNOWN", "INVALID"] {
            let mut close = false;
            assert!(
                open_phone(&mut |_, _| Ok(reply(status, "")), &mut close, Offer::Ram)
                    .await
                    .is_err()
            );
            assert!(!close);
        }
        let mut close = false;
        let lost = open_phone(&mut |_, _| Err("private".into()), &mut close, Offer::Ram).await;
        assert!(close);
        let result = cleanup_error(lost.map(|_| ExitCode::SUCCESS), "close failed");
        assert_eq!(result.unwrap_err(), "USB PHONE OPEN failed; close failed");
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
        let mut remove = None;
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
            ADDRESS,
            &mut remove,
        )
        .await
        .unwrap();
        assert_eq!(remove, Some(ADDRESS));
        assert!(steps.next().is_none());
    }

    #[tokio::test]
    async fn refused_or_missing_confirmation_never_opens_http() {
        for response in [Ok(reply("ERROR", "")), Err("PHONE CONFIRM 000007".into())] {
            let (tx, rx) = mpsc::channel(1);
            let (accept, accepted) = oneshot::channel();
            tx.try_send((7, accept)).unwrap();
            let mut remove = None;
            let error = compare(
                &mut |_, _| response.clone(),
                rx,
                std::future::pending(),
                ADDRESS,
                &mut remove,
            )
            .await
            .unwrap_err();
            assert!(!error.contains("000007"));
            assert!(accepted.await.is_err());
            assert_eq!(remove, Some(ADDRESS));
        }
        for success in [true, false] {
            let (_, rx) = mpsc::channel(1);
            let mut remove = None;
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
            let error = compare(&mut |_, _| panic!(), rx, pair, ADDRESS, &mut remove)
                .await
                .unwrap_err();
            assert!(!error.contains("private"));
            assert_eq!(
                remove,
                success.then_some(ADDRESS),
                "only remove a pairing we created"
            );
        }
    }

    #[test]
    fn pairing_errors_report_the_stage_without_peer_data() {
        assert_eq!(
            pairing_failure(ErrorKind::AuthenticationRejected, true),
            "BlueZ pairing failed after Numeric Comparison (authentication rejected)"
        );
        assert_eq!(
            pairing_failure(ErrorKind::InvalidAddress("private".into()), false),
            "BlueZ pairing failed before Numeric Comparison (no further detail)"
        );
    }

    #[tokio::test]
    async fn a_pairing_timeout_still_removes_the_fresh_peer() {
        let (_, rx) = mpsc::channel(1);
        let mut remove = None;
        let mut command = |_: &str, _| panic!();
        let pair = compare(
            &mut command,
            rx,
            std::future::pending(),
            ADDRESS,
            &mut remove,
        );
        assert!(within(Duration::ZERO, "pairing", pair).await.is_err());
        assert_eq!(remove, Some(ADDRESS));
        let failed = |kind| {
            Err(bluer::Error {
                kind,
                message: "private".into(),
            })
        };
        assert!(removed(failed(ErrorKind::DoesNotExist)));
        assert!(!removed(failed(ErrorKind::Failed)));
    }
}
