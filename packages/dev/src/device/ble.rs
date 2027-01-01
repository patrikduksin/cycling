//! `refused` talks raw ATT on the fixed ATT channel, so bluetoothd's GATT
//! client cannot raise the link's security on its own. Each report carries
//! the link's key size: 0 means unencrypted.

mod companion;
mod sensor;
mod usb_pair;

use std::future::Future;
use std::io::Read as _;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use bluer::l2cap::{Security, SecurityLevel, SeqPacket, Socket, SocketAddr};
use bluer::{Adapter, Address, AddressType, Uuid};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{Args, Paths, Result, usb};

const SYNC_SERVICE: &str = "56414e41-0001-4c69-6e6b-c606c606c606";
const PSM: u16 = 0x0081;
const ATT_CID: u16 = 4;
const DISCOVERY: Duration = Duration::from_secs(20);
const CONNECT: Duration = Duration::from_secs(15);
const ATT_REPLY: Duration = Duration::from_secs(15);
const PAIR: Duration = Duration::from_secs(40);
const LEAVE: Duration = Duration::from_secs(5);
const REMINDER: Duration = Duration::from_secs(45);
const PHONE_FRAME: usize = 256;
// A 251-byte data packet also carries the L2CAP header and SDU length.
const PHONE_PIECE: usize = 251 - 4 - 2;
const MAX_BODY: usize = 4 * 1024 * 1024;
const HTTP_MTU: u16 = 512;
const METHODS: &[&str] = &["GET", "HEAD", "PUT", "POST", "DELETE", "OPTIONS"];
const CHARACTERISTICS: &[(&str, &str)] = &[("0002", "psm"), ("0003", "revision"), ("0004", "ack")];

pub const USAGE: &str = "  ble-security STEP          refused | pair [--forget-first] | served | notified: the phone link
                             refuses unbonded access and serves the bonded host (--address A,
                             --address-type random|public)
  ble-http METHOD PATH [BODY|@FILE]...
                             HTTP over the bonded, encrypted L2CAP channel as the phone sends it
                             (--piece N, --mtu N, --timeout S, --body, --keep, --adapters)
  ble-http --usb-pair [--card|--library] METHOD PATH [BODY|@FILE]...
                             Verify a fresh test peer over USB, send HTTP requests (bodies up to
                             4 MiB), and remove the temporary pairing afterwards. Defaults to RAM
                             (PHONE OPEN); --card opens eMMC (PHONE OPEN CARD) for card rides,
                             /api/course and /api/workouts. --library includes internal flash rides
  ble-http --usb-pair --companion [--library|--card [recent|id]]
                             One native sync pass over JSON lines on stdin and stdout.
                             --card offers the latest eMMC ride, recent offers up to 32, id selects one
                             --library offers up to 32 rides per durable journal, newest first
  ble-sensor hr|csc          Advertise one temporary public HR (180D/2A37) or CSC (1816/2A5B)
                             test peripheral, connect the C606 over USB, send deterministic
                             notifications, verify BLE SENSOR STATUS and RIDE STATUS, and disconnect
                             (--timeout S). Add --battery PCT to expose 180F/2A19 and check the read";

fn sync_service() -> Uuid {
    Uuid::parse_str(SYNC_SERVICE).expect("the sync service is a UUID")
}

fn say(value: Value) {
    println!("{value}");
}

async fn within<T>(limit: Duration, what: &str, work: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(limit, work)
        .await
        .map_err(|_| format!("{what} did not finish within {} s", limit.as_secs()))
}

#[derive(Clone, Copy)]
struct Peer {
    address: Address,
    kind: AddressType,
}

async fn peer(adapter: &Adapter, args: &mut Args, limit: Duration) -> Result<(Peer, &'static str)> {
    let kind = match args.take_value("address-type")?.as_deref() {
        None | Some("random") => AddressType::LeRandom,
        Some("public") => AddressType::LePublic,
        Some(other) => return Err(format!("--address-type is random or public, not {other}")),
    };
    if let Some(address) = args.take_value("address")? {
        let address = address
            .parse()
            .map_err(|_| format!("{address} is not a Bluetooth address"))?;
        return Ok((Peer { address, kind }, "address"));
    }
    Ok((discover(adapter, limit, None).await?, "service"))
}

async fn discover(adapter: &Adapter, limit: Duration, target: Option<Address>) -> Result<Peer> {
    let service = sync_service();
    let filter = bluer::DiscoveryFilter {
        transport: bluer::DiscoveryTransport::Le,
        uuids: [service].into(),
        ..Default::default()
    };
    adapter
        .set_discovery_filter(filter)
        .await
        .map_err(|e| format!("discovery filter: {e}"))?;
    // Discovery runs while the stream lives.
    let _discovering = adapter
        .discover_devices()
        .await
        .map_err(|e| format!("discovery: {e}"))?;
    let found = within(
        limit,
        "discovery of a device advertising the sync service",
        async {
            loop {
                for address in adapter.device_addresses().await.unwrap_or_default() {
                    if target.is_some_and(|target| target != address) {
                        continue;
                    }
                    let Ok(device) = adapter.device(address) else {
                        continue;
                    };
                    let offers = device
                        .uuids()
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|uuids| uuids.contains(&service));
                    let near = device.rssi().await.ok().flatten().is_some()
                        || device.is_connected().await.unwrap_or(false);
                    if offers && near {
                        let kind = device.address_type().await.unwrap_or(AddressType::LeRandom);
                        return Peer { address, kind };
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        },
    )
    .await;
    found.map_err(|why| format!("{why}; is it on, bonded or pairable, and not recording?"))
}

async fn leave(adapter: &Adapter, peer: Peer) -> bool {
    let Ok(device) = adapter.device(peer.address) else {
        return false;
    };
    if !device.is_connected().await.unwrap_or(false) || device.disconnect().await.is_err() {
        return false;
    }
    within(LEAVE, "the link going down", async {
        while device.is_connected().await.unwrap_or(false) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok()
}

/// An LE L2CAP channel to `peer` at security `level`; the kernel pairs
/// first unless BlueZ holds a bond.
async fn open(
    peer: Peer,
    level: SecurityLevel,
    psm: u16,
    cid: u16,
    mtu: Option<u16>,
) -> Result<SeqPacket> {
    let failed = |what: &'static str| move |error: std::io::Error| format!("L2CAP {what}: {error}");
    let socket = Socket::<SeqPacket>::new_seq_packet().map_err(failed("socket"))?;
    let local = SocketAddr {
        addr: Address::any(),
        addr_type: AddressType::LePublic,
        psm: 0,
        cid,
    };
    socket.bind(local).map_err(failed("bind"))?;
    if let Some(mtu) = mtu {
        socket.set_recv_mtu(mtu).map_err(failed("receive MTU"))?;
    }
    socket
        .set_security(Security { level, key_size: 0 })
        .map_err(failed("security"))?;
    let remote = SocketAddr {
        addr: peer.address,
        addr_type: peer.kind,
        psm,
        cid,
    };
    within(
        CONNECT,
        &format!("the L2CAP connect to {}", peer.address),
        socket.connect(remote),
    )
    .await?
    .map_err(failed("connect"))
}

fn key_size(channel: &SeqPacket) -> u8 {
    channel
        .as_ref()
        .security()
        .map_or(0, |security| security.key_size)
}

struct Att {
    channel: SeqPacket,
    notified: Vec<Vec<u8>>,
}

impl Att {
    async fn pdu(&self, limit: Duration, what: &str) -> Result<Vec<u8>> {
        let mut buffer = vec![0; 517];
        let read = within(limit, what, self.channel.recv(&mut buffer))
            .await?
            .map_err(|e| format!("ATT: {e}"))?;
        if read == 0 {
            return Err("the device closed the ATT channel".into());
        }
        buffer.truncate(read);
        Ok(buffer)
    }

    async fn request(
        &mut self,
        pdu: &[u8],
        reply: u8,
    ) -> Result<std::result::Result<Vec<u8>, String>> {
        within(ATT_REPLY, "an ATT request's send", self.channel.send(pdu))
            .await?
            .map_err(|e| format!("ATT: {e}"))?;
        loop {
            let answer = self
                .pdu(
                    ATT_REPLY,
                    &format!("the ATT reply to opcode {:#04x}", pdu[0]),
                )
                .await?;
            match answer[0] {
                0x1b => self.notified.push(answer),
                0x01 if answer.len() >= 5 => {
                    return Ok(Err(match answer[4] {
                        0x02 => "read_not_permitted".into(),
                        0x05 => "insufficient_authentication".into(),
                        0x0f => "insufficient_encryption".into(),
                        code => format!("att_error_{code:#04x}"),
                    }));
                }
                code if code == reply => return Ok(Ok(answer[1..].to_vec())),
                _ => {}
            }
        }
    }

    /// {psm|revision|ack: value handle}, from the characteristic
    /// declarations, which need no security.
    async fn characteristics(&mut self) -> Result<serde_json::Map<String, Value>> {
        let mut found = serde_json::Map::new();
        let mut start: u16 = 1;
        loop {
            let mut pdu = vec![0x08];
            pdu.extend(start.to_le_bytes());
            pdu.extend(0xffffu16.to_le_bytes());
            pdu.extend(0x2803u16.to_le_bytes());
            let Ok(body) = self.request(&pdu, 0x09).await? else {
                return Ok(found);
            };
            let size = usize::from(*body.first().ok_or("an empty Read By Type reply")?);
            if size < 7 {
                return Err(format!("Read By Type entries of {size} bytes"));
            }
            let mut last = start;
            for entry in body[1..].chunks_exact(size) {
                last = u16::from_le_bytes([entry[0], entry[1]]);
                let value_handle = u16::from_le_bytes([entry[3], entry[4]]);
                let uuid = &entry[5..];
                if uuid.len() == 16 {
                    let text: String = uuid.iter().rev().map(|b| format!("{b:02x}")).collect();
                    if let Some((_, name)) = CHARACTERISTICS
                        .iter()
                        .find(|(short, _)| text.starts_with("56414e41") && &text[8..12] == *short)
                    {
                        found.insert((*name).into(), json!(value_handle));
                    }
                }
            }
            if last == u16::MAX {
                return Ok(found);
            }
            start = last + 1;
        }
    }

    async fn read(&mut self, handle: u16) -> Result<Value> {
        let mut pdu = vec![0x0a];
        pdu.extend(handle.to_le_bytes());
        Ok(match self.request(&pdu, 0x0b).await? {
            Ok(body) => json!({"ok": true, "value": hex(&body)}),
            Err(error) => json!({"ok": false, "error": error}),
        })
    }

    async fn write(&mut self, handle: u16, value: &[u8]) -> Result<Value> {
        let mut pdu = vec![0x12];
        pdu.extend(handle.to_le_bytes());
        pdu.extend(value);
        Ok(match self.request(&pdu, 0x13).await? {
            Ok(_) => json!({"ok": true}),
            Err(error) => json!({"ok": false, "error": error}),
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .filter_map(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok())
        .collect()
}

fn handle(handles: &serde_json::Map<String, Value>, name: &str) -> u16 {
    handles[name].as_u64().unwrap_or_default() as u16
}

async fn att_checks(peer: Peer, level: SecurityLevel, subscribe: bool) -> Result<Value> {
    let mut att = Att {
        channel: open(peer, level, 0, ATT_CID, None).await?,
        notified: Vec::new(),
    };
    let handles = att.characteristics().await?;
    let mut report = json!({"level": format!("{level:?}").to_lowercase(), "key_size": key_size(&att.channel), "handles": handles});
    if CHARACTERISTICS
        .iter()
        .any(|(_, name)| !handles.contains_key(*name))
    {
        report["error"] = json!("sync characteristics not found");
        return Ok(report);
    }
    let cccd = handle(&handles, "revision") + 1;
    report["revision_cccd_before"] = att.read(cccd).await?;
    for (_, name) in CHARACTERISTICS {
        report[format!("read_{name}")] = att.read(handle(&handles, name)).await?;
    }
    let ack = match report["read_ack"]["value"].as_str() {
        Some(value) => unhex(value),
        None => vec![0; 4],
    };
    report["write_ack"] = att.write(handle(&handles, "ack"), &ack).await?;
    if subscribe {
        report["write_revision_cccd"] = att.write(cccd, &[1, 0]).await?;
    }
    report["key_size"] = json!(key_size(&att.channel));
    Ok(report)
}

async fn notified(peer: Peer) -> Result<Value> {
    let mut att = Att {
        channel: open(peer, SecurityLevel::High, 0, ATT_CID, None).await?,
        notified: Vec::new(),
    };
    let handles = att.characteristics().await?;
    let mut report = json!({"key_size": key_size(&att.channel), "handles": handles});
    if !handles.contains_key("revision") {
        report["error"] = json!("sync characteristics not found");
        return Ok(report);
    }
    let revision = handle(&handles, "revision");
    report["revision_cccd"] = att.read(revision + 1).await?;
    let started = Instant::now();
    let is_revision = |pdu: &Vec<u8>| {
        pdu.len() >= 3 && pdu[0] == 0x1b && u16::from_le_bytes([pdu[1], pdu[2]]) == revision
    };
    let mut found = att.notified.iter().find(|pdu| is_revision(pdu)).cloned();
    while found.is_none() {
        let left = REMINDER.saturating_sub(started.elapsed());
        match att.pdu(left, "the revision's notification").await {
            Ok(pdu) if is_revision(&pdu) => found = Some(pdu),
            Ok(_) => {}
            Err(_) if started.elapsed() >= REMINDER => break,
            Err(error) => return Err(error),
        }
    }
    report["notified"] = match found {
        Some(pdu) => json!({"value": hex(&pdu[3..]), "after_ms": started.elapsed().as_millis()}),
        None => Value::Null,
    };
    Ok(report)
}

async fn l2cap_check(peer: Peer, level: SecurityLevel) -> Value {
    let level_name = format!("{level:?}").to_lowercase();
    match open(peer, level, PSM, 0, None).await {
        Ok(channel) => json!({"level": level_name, "opened": true, "key_size": key_size(&channel)}),
        Err(error) => json!({"level": level_name, "opened": false, "error": error}),
    }
}

/// BlueZ's `Bonded` property, which bluer does not expose.
fn bonded(adapter: &Adapter, peer: Peer) -> Option<bool> {
    use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
    let connection = dbus::blocking::Connection::new_system().ok()?;
    let path = format!(
        "/org/bluez/{}/dev_{}",
        adapter.name(),
        peer.address.to_string().replace(':', "_")
    );
    let proxy = connection.with_proxy("org.bluez", path, Duration::from_secs(5));
    proxy.get("org.bluez.Device1", "Bonded").ok()
}

async fn agent(
    session: &bluer::Session,
) -> Result<(
    bluer::agent::AgentHandle,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
)> {
    let digits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = digits.clone();
    let agent = bluer::agent::Agent {
        request_default: true,
        request_confirmation: Some(Box::new(move |request| {
            let shown = format!("{:06}", request.passkey);
            say(json!({ "confirm_digits": shown }));
            kept.lock().unwrap().push(shown);
            Box::pin(async { Ok(()) })
        })),
        request_authorization: Some(Box::new(|_| Box::pin(async { Ok(()) }))),
        authorize_service: Some(Box::new(|_| Box::pin(async { Ok(()) }))),
        ..Default::default()
    };
    let handle = session
        .register_agent(agent)
        .await
        .map_err(|e| format!("the BlueZ agent: {e}"))?;
    Ok((handle, digits))
}

async fn pair(session: &bluer::Session, adapter: &Adapter, peer: Peer) -> Result<Value> {
    let (_agent, digits) = agent(session).await?;
    let device = adapter.device(peer.address).map_err(|e| e.to_string())?;
    if !adapter
        .device_addresses()
        .await
        .unwrap_or_default()
        .contains(&peer.address)
    {
        return Ok(
            json!({"paired": false, "error": "BlueZ does not know the device; run discovery first"}),
        );
    }
    let started = Instant::now();
    let mut result = match within(PAIR, "pairing", device.pair()).await? {
        Ok(()) => json!({"paired": true}),
        Err(error) => {
            json!({"paired": false, "error": format!("{:?}", error.kind), "message": error.message})
        }
    };
    result["bonded"] = json!(bonded(adapter, peer));
    leave(adapter, peer).await;
    result["digits"] = json!(*digits.lock().unwrap());
    result["ms"] = json!(started.elapsed().as_millis());
    Ok(result)
}

fn passed(step: &str, report: &Value) -> bool {
    let att = &report["att"];
    let operations = ["read_psm", "read_revision", "read_ack", "write_ack"].map(|name| &att[name]);
    let key_size = att["key_size"].as_u64().unwrap_or(0);
    match step {
        "refused" => {
            key_size == 0
                && operations
                    .iter()
                    .all(|op| op["error"] == "insufficient_authentication")
                && report["l2cap"]["opened"] == false
        }
        "served" => {
            key_size > 0
                && operations.iter().all(|op| op["ok"] == true)
                && att["write_revision_cccd"]["ok"] == true
                && report["l2cap"]["opened"] == true
        }
        _ => key_size > 0 && !att["notified"].is_null(),
    }
}

async fn security(mut args: Args) -> Result<ExitCode> {
    let forget_first = args.take_flag("forget-first");
    let session = bluer::Session::new()
        .await
        .map_err(|e| format!("BlueZ: {e}"))?;
    let adapter = session
        .default_adapter()
        .await
        .map_err(|_| "no Bluetooth adapter on this machine")?;
    adapter
        .set_powered(true)
        .await
        .map_err(|e| format!("{}: {e}", adapter.name()))?;
    let (mut peer, _) = peer(&adapter, &mut args, DISCOVERY).await?;
    let step =
        match args.rest()?.as_slice() {
            [step] if matches!(step.as_str(), "refused" | "pair" | "served" | "notified") => {
                step.clone()
            }
            _ => return Err(
                "usage: cargo dev ble-security refused | pair [--forget-first] | served | notified"
                    .into(),
            ),
        };
    let mut report =
        json!({"step": step, "device": peer.address.to_string(), "service": SYNC_SERVICE});
    if forget_first {
        report["forgot"] = json!(adapter.remove_device(peer.address).await.is_ok());
        peer = discover(&adapter, DISCOVERY, None).await?;
    }
    if step == "pair" {
        let paired = pair(&session, &adapter, peer).await?;
        for (key, value) in paired.as_object().unwrap() {
            report[key] = value.clone();
        }
        let expected = !forget_first;
        let held = report["paired"] == expected;
        say(report);
        return Ok(if held {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    leave(&adapter, peer).await;
    if step == "notified" {
        report["att"] = notified(peer).await?;
    } else {
        let level = if step == "refused" {
            SecurityLevel::Low
        } else {
            SecurityLevel::High
        };
        report["att"] = att_checks(peer, level, step == "served").await?;
        leave(&adapter, peer).await;
        report["l2cap"] = l2cap_check(peer, level).await;
    }
    leave(&adapter, peer).await;
    let held = passed(&step, &report);
    report["passed"] = json!(held);
    say(report);
    Ok(if held {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

type Request = (String, String, Vec<u8>);

fn read_body(path: &str) -> Result<Vec<u8>> {
    if path.is_empty() {
        return Err("expected a file path after @".into());
    }
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_BODY as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() > MAX_BODY {
        return Err(format!("{path}: request body exceeds {MAX_BODY} bytes"));
    }
    Ok(bytes)
}

fn requests(words: &[String]) -> Result<Vec<Request>> {
    let mut found = Vec::new();
    let mut words = words.iter().peekable();
    while let Some(method) = words.next() {
        let method = method.to_uppercase();
        let path = words.next().filter(|_| METHODS.contains(&method.as_str()));
        let path = path.ok_or_else(|| format!("expected METHOD PATH, got {method}"))?;
        let body = match words.next_if(|word| !METHODS.contains(&word.to_uppercase().as_str())) {
            Some(file) if file.starts_with('@') => read_body(&file[1..])?,
            Some(text) => {
                if text.len() > MAX_BODY {
                    return Err(format!("request body exceeds {MAX_BODY} bytes"));
                }
                text.as_bytes().to_vec()
            }
            None => Vec::new(),
        };
        found.push((method, path.clone(), body));
    }
    if found.is_empty() {
        return Err("give METHOD PATH pairs, such as GET /api/status".into());
    }
    Ok(found)
}

fn request_bytes(method: &str, path: &str, body: &[u8]) -> Vec<u8> {
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: vana\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !body.is_empty() {
        head += "Content-Type: application/json\r\n";
    }
    let mut bytes = (head + "\r\n").into_bytes();
    bytes.extend(body);
    bytes
}

fn phone_frames(request: &[u8]) -> Vec<u8> {
    let mut wire = Vec::new();
    for part in request.chunks(PHONE_FRAME - 2) {
        wire.extend((part.len() as u16).to_le_bytes());
        wire.extend(part);
    }
    wire
}

fn take_frame(stream: &[u8]) -> Option<&[u8]> {
    let length = usize::from(u16::from_le_bytes([*stream.first()?, *stream.get(1)?]));
    stream.get(..2 + length)
}

struct Channel {
    channel: SeqPacket,
    sent: usize,
    received: usize,
    reply: Duration,
}

impl Channel {
    fn new(channel: SeqPacket, reply: Duration) -> Self {
        Self {
            channel,
            sent: 0,
            received: 0,
            reply,
        }
    }

    async fn transfer(
        &mut self,
        wire: &[u8],
        piece: usize,
        mut receive: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<Duration> {
        for sdu in wire.chunks(piece) {
            let sent = within(self.reply, "the request's send", self.channel.send(sdu))
                .await?
                .map_err(|e| format!("send: {e}"))?;
            if sent != sdu.len() {
                return Err("short L2CAP send".into());
            }
        }
        let started = Instant::now();
        let mut stream = Vec::new();
        let mut buffer = vec![0; 4096];
        loop {
            while let Some(frame) = take_frame(&stream) {
                self.received += 1;
                receive(frame)?;
                let used = frame.len();
                stream.drain(..used);
                if used == 2 {
                    if !stream.is_empty() {
                        return Err(format!("{} bytes after the end frame", stream.len()));
                    }
                    return Ok(started.elapsed());
                }
            }
            let read = within(
                self.reply,
                "the device's response frame",
                self.channel.recv(&mut buffer),
            )
            .await?
            .unwrap_or(0);
            if read == 0 {
                return Err("the device closed the channel".into());
            }
            stream.extend(&buffer[..read]);
        }
    }

    async fn exchange(
        &mut self,
        request: &[u8],
        piece: usize,
    ) -> Result<(Vec<u8>, usize, Duration)> {
        let wire = phone_frames(request);
        self.sent += request.len().div_ceil(PHONE_FRAME - 2);
        let mut response = Vec::new();
        let took = self
            .transfer(&wire, piece, |frame| {
                response.extend_from_slice(&frame[2..]);
                Ok(())
            })
            .await?;
        Ok((response, wire.len().div_ceil(piece), took))
    }
}

fn adapters() -> Value {
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/bluetooth")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("hci"))
        .collect();
    names.sort();
    json!({ "adapters": names })
}

fn number<T: std::str::FromStr>(args: &mut Args, name: &str, default: T) -> Result<T> {
    args.take_value(name)?
        .map(|value| {
            value
                .parse()
                .map_err(|_| format!("--{name} takes a number, not {value}"))
        })
        .transpose()
        .map(|value| value.unwrap_or(default))
}

struct Http {
    piece: usize,
    mtu: u16,
    reply: Duration,
    whole: bool,
}

fn check_usb_pair_flags(args: &Args, usb_pair: bool, companion: bool) -> Result<()> {
    if companion && !usb_pair {
        return Err("--companion requires --usb-pair".into());
    }
    if !usb_pair
        && args
            .words
            .iter()
            .any(|word| matches!(word.split('=').next(), Some("--card" | "--library")))
    {
        return Err("--card and --library require --usb-pair".into());
    }
    Ok(())
}

async fn http(
    mut args: Args,
    paths: &Paths,
    lock: &usb::DeviceLock,
    port: Option<&str>,
) -> Result<ExitCode> {
    let usb_pair = args.take_flag("usb-pair");
    let companion = args.take_flag("companion");
    check_usb_pair_flags(&args, usb_pair, companion)?;
    if !usb_pair && args.take_flag("adapters") {
        say(adapters());
        return Ok(ExitCode::SUCCESS);
    }
    let http = Http {
        piece: number(&mut args, "piece", PHONE_PIECE)?.max(1),
        mtu: number(&mut args, "mtu", HTTP_MTU)?,
        reply: Duration::try_from_secs_f64(number(&mut args, "timeout", 20.0f64)?)
            .map_err(|_| "invalid --timeout")?
            .max(Duration::from_millis(100)),
        whole: args.take_flag("body"),
    };
    let mode = if usb_pair {
        Some(usb_pair::mode(&args, &http, companion)?)
    } else {
        None
    };
    let keep = args.take_flag("keep");
    let session = bluer::Session::new()
        .await
        .map_err(|e| format!("BlueZ: {e}"))?;
    let adapter = session
        .default_adapter()
        .await
        .map_err(|_| "no Bluetooth adapter on this machine")?;
    adapter
        .set_powered(true)
        .await
        .map_err(|e| format!("{}: {e}", adapter.name()))?;
    if let Some(mode) = mode {
        let port = lock.port(port, paths)?;
        return usb_pair::run(&session, &adapter, &port, http, mode).await;
    }
    let (peer, found_by) = peer(&adapter, &mut args, Duration::from_secs(15)).await?;
    let requests = requests(&args.rest()?)?;
    let _agent = agent(&session).await?;
    let started = Instant::now();
    let opened = open(peer, SecurityLevel::High, PSM, 0, Some(http.mtu)).await?;
    say(
        json!({"device": peer.address.to_string(), "found_by": found_by, "connect_ms": started.elapsed().as_millis()}),
    );
    let code = send(opened, http, &requests, say).await;
    if !keep {
        say(json!({ "left": leave(&adapter, peer).await }));
    }
    Ok(code)
}

impl Http {
    fn request_piece(&self, mtu: Option<usize>) -> usize {
        self.piece.min(mtu.filter(|&n| n > 0).unwrap_or(48))
    }
}

async fn send(
    opened: SeqPacket,
    http: Http,
    requests: &[Request],
    mut emit: impl FnMut(Value),
) -> ExitCode {
    let piece = http.request_piece(opened.send_mtu().ok());
    let mut channel = Channel::new(opened, http.reply);
    let mut code = ExitCode::SUCCESS;
    for (method, path, body) in requests {
        let mut report = json!({ "request": format!("{method} {path}") });
        if !body.is_empty() {
            report["request_body_bytes"] = json!(body.len());
        }
        let frames =
            |channel: &Channel| json!({"sent": channel.sent, "received": channel.received});
        let start = Instant::now();
        let (response, sdus, took) = match channel
            .exchange(&request_bytes(method, path, body), piece)
            .await
        {
            Ok(exchanged) => exchanged,
            Err(error) => {
                report["error"] = json!(error);
                report["frames"] = frames(&channel);
                emit(report);
                code = ExitCode::FAILURE;
                break;
            }
        };
        report["total_ms"] = json!(start.elapsed().as_millis());
        report["piece"] = json!(piece);
        let split = response.windows(4).position(|w| w == b"\r\n\r\n");
        let (head, body) = match split {
            Some(at) => (&response[..at], &response[at + 4..]),
            None => (&response[..], &[][..]),
        };
        let head: String = head.iter().map(|&b| char::from(b)).collect();
        let mut lines = head.split("\r\n");
        report["request_sdus"] = json!(sdus);
        report["status"] = json!(lines.next().unwrap_or_default());
        report["headers"] = json!(lines.collect::<Vec<_>>());
        report["body_bytes"] = json!(body.len());
        report["body_sha256"] = json!(hex(&Sha256::digest(body)));
        report["ms"] = json!(took.as_millis());
        report["frames"] = frames(&channel);
        if http.whole || body.len() <= 600 {
            report["body"] = json!(String::from_utf8_lossy(body));
        }
        emit(report);
    }
    code
}

pub fn run(paths: &Paths, op: &str, args: Args, port: Option<&str>) -> Result<ExitCode> {
    let lock = usb::DeviceLock::acquire(paths)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio: {e}"))?;
    match op {
        "ble-security" => runtime.block_on(security(args)),
        "ble-sensor" => runtime.block_on(sensor::run(args, paths, &lock, port)),
        _ => runtime.block_on(http(args, paths, &lock, port)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn requests_group_a_method_a_path_and_an_optional_body() {
        let found = requests(&words(
            "GET /api/status put /api/wifi {\"ssid\":\"x\"} POST /api/wifi/scan",
        ))
        .unwrap();
        assert_eq!(
            found,
            [
                ("GET".into(), "/api/status".into(), vec![]),
                (
                    "PUT".into(),
                    "/api/wifi".into(),
                    b"{\"ssid\":\"x\"}".to_vec()
                ),
                ("POST".into(), "/api/wifi/scan".into(), vec![]),
            ]
        );
        assert_eq!(
            requests(&words("/api/status")).unwrap_err(),
            "expected METHOD PATH, got /API/STATUS"
        );
        assert!(requests(&[]).is_err());
    }

    fn check_frames(request: &[u8]) {
        let wire = phone_frames(request);
        assert_eq!(wire.len(), request.len() + 2 * request.len().div_ceil(254));
        let mut wire = wire.as_slice();
        let mut read = Vec::new();
        while let Some(frame) = take_frame(wire) {
            assert!((3..=PHONE_FRAME).contains(&frame.len()));
            read.extend_from_slice(&frame[2..]);
            wire = &wire[frame.len()..];
        }
        assert!(wire.is_empty());
        assert_eq!(read, request);
    }

    #[test]
    fn phone_request_fragments_follow_the_send_mtu_and_piece_limit() {
        let mut http = Http {
            piece: PHONE_FRAME,
            mtu: 23,
            reply: Duration::from_secs(1),
            whole: false,
        };
        assert_eq!(http.request_piece(None), 48);
        assert_eq!(http.request_piece(Some(0)), 48);
        assert_eq!(http.request_piece(Some(23)), 23);
        assert_eq!(http.request_piece(Some(512)), PHONE_FRAME);
        http.piece = PHONE_PIECE;
        assert_eq!(http.request_piece(Some(256)), 245);
        http.piece = 17;
        assert_eq!(http.request_piece(Some(512)), 17);
    }

    #[test]
    fn a_request_travels_in_phone_frames_split_into_pieces_and_reads_back() {
        let request = request_bytes("PUT", "/api/wifi", &[b'x'; 300]);
        assert!(request.starts_with(b"PUT /api/wifi HTTP/1.1\r\nHost: vana\r\nContent-Length: 300\r\nContent-Type: application/json\r\n\r\n"));
        check_frames(&request);
        assert_eq!(
            take_frame(&[3, 0, 1]),
            None,
            "a frame waits for all its bytes"
        );
    }

    fn gpx_track(points: usize) -> String {
        use std::fmt::Write as _;

        let mut gpx = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><gpx version=\"1.1\"><trk><trkseg>",
        );
        for i in 0..points {
            write!(
                gpx,
                "<trkpt lat=\"-33.{:06}\" lon=\"-70.{:06}\"><ele>620.5</ele></trkpt>",
                300_000 + i,
                600_000 + i
            )
            .unwrap();
        }
        gpx.push_str("</trkseg></trk></gpx>");
        gpx
    }

    #[test]
    fn course_uploads_preserve_gpx_and_enforce_body_limits() {
        let dir = std::env::temp_dir().join(format!("ble-http-body-{}", crate::nanos()));
        std::fs::create_dir_all(&dir).unwrap();

        let gpx = gpx_track(4_000);
        assert!(gpx.len() > 200_000 && gpx.len() < MAX_BODY);
        let gpx_path = dir.join("course.gpx");
        std::fs::write(&gpx_path, &gpx).unwrap();

        let exact_path = dir.join("exact.bin");
        std::fs::write(&exact_path, vec![b'a'; MAX_BODY]).unwrap();
        let over_path = dir.join("over.bin");
        std::fs::write(&over_path, vec![b'b'; MAX_BODY + 1]).unwrap();

        let parsed = requests(&[
            "PUT".into(),
            "/api/course".into(),
            format!("@{}", gpx_path.display()),
            "GET".into(),
            "/api/course".into(),
        ])
        .unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, "PUT");
        assert_eq!(parsed[0].1, "/api/course");
        assert_eq!(parsed[0].2, gpx.as_bytes());
        assert!(parsed[1].2.is_empty());

        check_frames(&request_bytes("PUT", "/api/course", &parsed[0].2));

        let put = |body: String| requests(&["PUT".into(), "/api/course".into(), body]);
        let exact = put(format!("@{}", exact_path.display())).unwrap();
        assert_eq!(exact[0].2.len(), MAX_BODY);
        for body in [
            format!("@{}", over_path.display()),
            "x".repeat(MAX_BODY + 1),
        ] {
            assert!(put(body).unwrap_err().contains(&MAX_BODY.to_string()));
        }
        assert!(put("@".into()).is_err());
        assert!(put(format!("@{}", dir.join("missing.gpx").display())).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn card_and_companion_flags_require_usb_pair() {
        let check = |words: &[&str], usb_pair, companion| {
            let args = Args {
                words: words.iter().map(|s| s.to_string()).collect(),
            };
            check_usb_pair_flags(&args, usb_pair, companion)
        };
        assert!(check(&["GET", "/api/course"], false, false).is_ok());
        assert!(check(&["--library"], true, true).is_ok());
        assert!(check(&["--library"], false, false).is_err());
        assert!(check(&["--library=recent"], false, false).is_err());
        assert!(check(&["--card", "GET", "/api/course"], true, false).is_ok());
        assert!(check(&["--card", "GET", "/api/course"], false, false).is_err());
        assert!(check(&["--card=recent", "GET", "/api/course"], false, false).is_err());
        assert!(check(&[], false, true).is_err());
    }

    #[tokio::test]
    async fn channel_exchange_streams_a_multi_frame_gpx_upload() {
        use std::os::{fd::IntoRawFd, unix::net::UnixDatagram};

        let (host, peer) = UnixDatagram::pair().unwrap();
        host.set_nonblocking(true).unwrap();
        // SAFETY: transfer ownership of a live nonblocking packet socket.
        let socket = unsafe { SeqPacket::from_raw_fd(host.into_raw_fd()).unwrap() };
        let mut channel = Channel::new(socket, Duration::from_secs(5));

        let request = request_bytes("PUT", "/api/course", gpx_track(500).as_bytes());
        let expected_wire = phone_frames(&request);
        let piece = 23;
        let expected_sdus = expected_wire.len().div_ceil(piece);
        let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n{\"loaded\":true}";
        let reply_frame = phone_frames(reply);

        let server = std::thread::spawn(move || {
            let mut received = Vec::new();
            let mut buf = [0u8; 64];
            for _ in 0..expected_sdus {
                let n = peer.recv(&mut buf).unwrap();
                received.extend_from_slice(&buf[..n]);
            }
            peer.send(&reply_frame).unwrap();
            peer.send(&[0, 0]).unwrap();
            received
        });

        let (response, sdus, _) = channel.exchange(&request, piece).await.unwrap();
        let received = server.join().unwrap();
        assert_eq!(sdus, expected_sdus);
        assert_eq!(received, expected_wire);
        assert_eq!(response, reply);
    }

    #[test]
    fn each_step_passes_only_on_what_it_checks() {
        let refused_op = json!({"ok": false, "error": "insufficient_authentication"});
        let refused = json!({
            "att": {"key_size": 0, "read_psm": refused_op, "read_revision": refused_op, "read_ack": refused_op, "write_ack": refused_op},
            "l2cap": {"opened": false},
        });
        assert!(passed("refused", &refused));
        let mut encrypted = refused.clone();
        encrypted["att"]["key_size"] = json!(16);
        assert!(
            !passed("refused", &encrypted),
            "an encrypted link proves no refusal"
        );
        let ok = json!({"ok": true});
        let served = json!({
            "att": {"key_size": 16, "read_psm": ok, "read_revision": ok, "read_ack": ok, "write_ack": ok, "write_revision_cccd": ok},
            "l2cap": {"opened": true},
        });
        assert!(passed("served", &served));
        assert!(!passed("served", &refused));
        assert!(passed(
            "notified",
            &json!({"att": {"key_size": 16, "notified": {"value": "01"}}})
        ));
        assert!(!passed(
            "notified",
            &json!({"att": {"key_size": 16, "notified": null}})
        ));
    }
}
