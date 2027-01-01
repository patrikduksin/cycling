use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use bluer::gatt::{
    WriteOp,
    remote::{Characteristic, CharacteristicWriteRequest},
};
use std::collections::HashMap;
use std::io::{BufRead, Read as _, Write};
use tokio::sync::mpsc;

const LINE: u64 = 8 * 1024;
const RESPONSE: usize = 4 * 1024 * 1024;

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Operation {
    Exchange {
        channel: u32,
        send: String,
        timeout_ms: u32,
    },
    Ack {
        revision: u32,
    },
}

fn next(
    input: &mut impl BufRead,
    output: &mut impl Write,
    reply: Value,
    revision: u32,
) -> Result<Option<Operation>> {
    writeln!(output, "{reply}")
        .and_then(|_| output.flush())
        .map_err(|_| "could not write companion reply")?;
    let mut line = Vec::new();
    input
        .take(LINE)
        .read_until(b'\n', &mut line)
        .map_err(|_| "could not read companion request")?;
    if line.is_empty() {
        return Ok(None);
    }
    if !line.ends_with(b"\n") {
        return Err("companion request too long or missing newline".into());
    }
    let op = serde_json::from_slice(&line).map_err(|_| "invalid companion request")?;
    match op {
        Operation::Ack { revision: asked } if asked != revision => {
            Err("wrong companion revision".into())
        }
        _ => Ok(Some(op)),
    }
}

fn reopen(current: u32, requested: u32) -> Result<bool> {
    if requested == current {
        Ok(false)
    } else if current.checked_add(1) == Some(requested) {
        Ok(true)
    } else {
        Err("unexpected companion channel".into())
    }
}

async fn characteristics(
    device: &bluer::Device,
) -> bluer::Result<HashMap<&'static str, Characteristic>> {
    let mut found = HashMap::new();
    for service in device.services().await? {
        if service.uuid().await? != sync_service() {
            continue;
        }
        for value in service.characteristics().await? {
            let uuid = value.uuid().await?.to_string();
            if let Some((_, name)) = CHARACTERISTICS
                .iter()
                .find(|(short, _)| uuid == SYNC_SERVICE.replace("0001", short))
            {
                found.insert(*name, value);
            }
        }
    }
    Ok(found)
}

pub(super) async fn run(device: &bluer::Device, peer: Peer, http: Http) -> Result<ExitCode> {
    let found = characteristics(device)
        .await
        .map_err(|_| "GATT discovery failed")?;
    let get = |name| found.get(name).ok_or("missing sync characteristic");
    if get("psm")?
        .read()
        .await
        .map_err(|_| "GATT PSM read failed")?
        != PSM.to_le_bytes()
    {
        return Err("unexpected sync PSM".into());
    }
    let value = get("revision")?;
    let bytes: [u8; 4] = value
        .read()
        .await
        .map_err(|_| "GATT revision read failed")?
        .try_into()
        .map_err(|_| "invalid sync revision")?;
    let subscription = value
        .notify_io()
        .await
        .map_err(|_| "revision subscription failed")?;
    let notified = within(ATT_REPLY, "revision notification", subscription.recv())
        .await?
        .map_err(|_| "revision notification failed")?;
    if notified != bytes {
        return Err("revision notification disagrees with GATT read".into());
    }
    let ack = get("ack")?;
    let opened = usb_pair::channel(peer, http.mtu).await?;
    let rx_mtu = opened.recv_mtu().map_err(|_| "missing L2CAP receive MTU")?;
    let piece = |opened: &SeqPacket| {
        http.request_piece(opened.send_mtu().ok())
            .min(PHONE_FRAME)
            .min(usize::from(http.mtu))
    };
    let mut channel = Channel::new(opened, http.reply);
    let mut current = 1;
    let revision = u32::from_le_bytes(bytes);

    // Blocking stdio must not keep the runtime or pairing alive past the deadline.
    let (to_pipe, mut replies) = mpsc::channel(1);
    let (requests, mut from_pipe) = mpsc::channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let mut input = std::io::stdin().lock();
            let mut output = std::io::stdout();
            while let Some(reply) = replies.blocking_recv() {
                if requests
                    .blocking_send(next(&mut input, &mut output, reply, revision))
                    .is_err()
                {
                    break;
                }
            }
        })
        .map_err(|_| "could not start companion pipe")?;
    let mut reply = json!({"revision": revision, "att_mtu": subscription.mtu(), "rx_mtu": rx_mtu});
    loop {
        to_pipe
            .send(reply)
            .await
            .map_err(|_| "companion pipe closed")?;
        reply = match from_pipe.recv().await.ok_or("companion pipe closed")?? {
            None => return Ok(ExitCode::SUCCESS),
            Some(Operation::Exchange {
                send,
                timeout_ms,
                channel: requested,
            }) => {
                // A reminder after a partial listing opens another CoC on the same connection.
                if reopen(current, requested)? {
                    drop(channel);
                    let reminder = within(ATT_REPLY, "activity reminder", subscription.recv())
                        .await?
                        .map_err(|_| "activity reminder failed")?;
                    if reminder != bytes {
                        return Err("revision changed while indexing".into());
                    }
                    channel = Channel::new(usb_pair::channel(peer, http.mtu).await?, http.reply);
                    current = requested;
                }
                let size = piece(&channel.channel);
                within(
                    Duration::from_millis(timeout_ms.into()),
                    "companion exchange",
                    exchange(&mut channel, size, &send),
                )
                .await??
            }
            Some(Operation::Ack { .. }) => {
                let request = CharacteristicWriteRequest {
                    op_type: WriteOp::Request,
                    ..Default::default()
                };
                ack.write_ext(&bytes, &request)
                    .await
                    .map_err(|_| "GATT ack write failed")?;
                if ack.read().await.map_err(|_| "GATT ack read failed")? != bytes {
                    return Err("GATT ack readback failed".into());
                }
                json!({"ok": true})
            }
        };
    }
}

fn collect(frames: &mut Vec<u8>, frame: &[u8]) -> Result<()> {
    if frame.len() > PHONE_FRAME || frames.len() + frame.len() > RESPONSE {
        return Err("companion response too large".into());
    }
    frames.extend_from_slice(frame);
    Ok(())
}

async fn exchange(channel: &mut Channel, piece: usize, send: &str) -> Result<Value> {
    let wire = B64.decode(send).map_err(|_| "invalid companion base64")?;
    if wire.is_empty() {
        return Err("empty companion exchange".into());
    }
    let mut frames = Vec::new();
    channel
        .transfer(&wire, piece, |frame| collect(&mut frames, frame))
        .await?;
    Ok(json!({"frames": B64.encode(frames)}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::{fd::IntoRawFd, unix::net::UnixDatagram};

    fn pair() -> (Channel, UnixDatagram) {
        let (host, peer) = UnixDatagram::pair().unwrap();
        host.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        // SAFETY: transfer ownership of a live nonblocking packet socket.
        let socket = unsafe { SeqPacket::from_raw_fd(host.into_raw_fd()).unwrap() };
        (Channel::new(socket, Duration::from_secs(1)), peer)
    }

    #[tokio::test]
    async fn native_lines_carry_the_exact_frames_across_packet_boundaries() {
        let (mut channel, peer) = pair();
        let mut input = &b"{\"op\":\"exchange\",\"channel\":1,\"send\":\"AwBHRVQ=\",\"timeout_ms\":5000}\n{\"op\":\"ack\",\"revision\":7}\n"[..];
        let mut output = Vec::new();
        let Some(Operation::Exchange {
            send,
            timeout_ms: 5000,
            ..
        }) = next(&mut input, &mut output, json!({"revision":7}), 7).unwrap()
        else {
            panic!()
        };
        let frames = [1, 0, 0xff, 2, 0, 0, 1, 0, 0];
        for sdu in frames.chunks(4) {
            peer.send(sdu).unwrap();
        }
        let response = exchange(&mut channel, 3, &send).await.unwrap();
        let mut packet = [0; 8];
        for expected in b"\x03\0GET".chunks(3) {
            let n = peer.recv(&mut packet).unwrap();
            assert_eq!(&packet[..n], expected);
        }
        assert!(peer.recv(&mut packet).is_err());
        assert!(matches!(
            next(&mut input, &mut output, response, 7).unwrap(),
            Some(Operation::Ack { .. })
        ));
        assert!(
            next(&mut input, &mut output, json!({"ok":true}), 7)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            output,
            format!(
                "{{\"revision\":7}}\n{{\"frames\":\"{}\"}}\n{{\"ok\":true}}\n",
                B64.encode(frames)
            )
            .as_bytes()
        );
    }

    #[test]
    fn only_a_new_pass_opens_the_next_channel() {
        assert!(!reopen(1, 1).unwrap());
        assert!(reopen(1, 2).unwrap());
        for (active, incoming) in [(1, 0), (1, 3), (2, 1), (u32::MAX, 0)] {
            assert!(reopen(active, incoming).is_err());
        }
    }

    #[test]
    fn invalid_input_and_broken_pipes_fail_without_echoing_data() {
        for line in [
            "private\n",
            "{\"op\":\"exchange\",\"channel\":2,\"send\":\"private\"}\n",
            "{\"op\":\"ack\",\"revision\":8}\n",
            "{\"op\":\"ack\",\"revision\":7}",
            &"x".repeat(LINE as usize + 1),
        ] {
            let error = next(&mut line.as_bytes(), &mut Vec::new(), Value::Null, 7)
                .err()
                .unwrap();
            assert!(!error.contains("private"));
        }
        let (mut output, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(reader);
        assert!(next(&mut &b""[..], &mut output, Value::Null, 7).is_err());
    }

    #[tokio::test]
    async fn reject_invalid_base64_and_bytes_after_the_terminator() {
        let (mut channel, peer) = pair();
        assert!(exchange(&mut channel, 23, "??").await.is_err());
        peer.send(&[0, 0, 42]).unwrap();
        assert!(exchange(&mut channel, 23, "AwBHRVQ=").await.is_err());
    }

    #[test]
    fn both_the_frame_and_the_whole_exchange_are_bounded() {
        assert!(collect(&mut Vec::new(), &[0; PHONE_FRAME + 1]).is_err());
        let mut frames = vec![0; RESPONSE - 2];
        collect(&mut frames, &[0, 0]).unwrap();
        assert!(collect(&mut frames, &[0, 0]).is_err());
        assert_eq!(frames.len(), RESPONSE);
    }

    #[tokio::test]
    async fn a_long_ride_crosses_the_64_kib_boundary() {
        let (mut channel, peer) = pair();
        let mut packet = [0; 4096];
        for frame in packet.chunks_mut(256) {
            frame[0] = 254;
        }
        for _ in 0..16 {
            peer.send(&packet).unwrap();
        }
        peer.send(&[0, 0]).unwrap();
        let reply = exchange(&mut channel, 23, "AwBHRVQ=").await.unwrap();
        let frames = B64.decode(reply["frames"].as_str().unwrap()).unwrap();
        assert_eq!(frames, [packet.repeat(16), vec![0, 0]].concat());
    }
}
