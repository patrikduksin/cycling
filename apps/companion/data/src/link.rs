//! The frames on the L2CAP channel to the bike computer (issue #560). iOS
//! encrypts the link once the two are bonded, and the device opens the
//! channel only over that bond, so the frames carry plain bytes. Each frame
//! is a `u16` LE length and that many bytes; an empty frame ends a response.

/// The device takes one frame per 256-byte SDU, so the phone's frames are
/// no longer either.
const FRAME: usize = 256;

fn frame(body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u16).to_le_bytes().to_vec();
    out.extend_from_slice(body);
    out
}

/// A request's frames, ready for the channel.
pub fn request(bytes: &[u8]) -> Vec<u8> {
    bytes.chunks(FRAME - 2).flat_map(frame).collect()
}

/// Whole frames' bodies, in order; bytes after the last whole frame are an error.
fn frames(mut bytes: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let length = match bytes {
            [lo, hi, ..] => u16::from_le_bytes([*lo, *hi]) as usize,
            _ => return Err("the bike computer sent half a frame".into()),
        };
        let body = bytes.get(2..2 + length).ok_or("the bike computer sent half a frame")?;
        out.push(body);
        bytes = &bytes[2 + length..];
    }
    Ok(out)
}

/// One response: the frames the Swift module read, joined up to the empty
/// frame that ends it.
pub fn response(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut plain = Vec::new();
    for part in frames(bytes)? {
        if part.is_empty() {
            return Ok(plain);
        }
        plain.extend_from_slice(part);
    }
    Err("the bike computer's reply ended early".into())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The device's side of the channel, as the firmware frames it: the
    /// request's frames joined, the response in frames of `piece` bytes and
    /// the empty frame after them.
    pub fn device(bytes: &[u8], serve: impl FnOnce(&[u8]) -> Vec<u8>) -> Vec<u8> {
        let request: Vec<u8> = frames(bytes).expect("whole frames from the phone").concat();
        let mut out: Vec<u8> = serve(&request).chunks(200).flat_map(frame).collect();
        out.extend(frame(&[]));
        out
    }

    #[test]
    fn a_channel_carries_requests_and_responses_both_ways() {
        let echo = |req: &[u8]| [b"HTTP/1.1 200 OK\r\n\r\n", req].concat();
        let long = vec![b'x'; 1000];
        for body in [&b"GET /api/status"[..], &long] {
            assert_eq!(response(&device(&request(body), echo)).unwrap(), echo(body));
        }
        assert!(frames(&request(&long)).unwrap().iter().all(|f| f.len() + 2 <= FRAME));
    }

    #[test]
    fn the_frames_are_a_length_and_plain_bytes() {
        assert_eq!(request(b"GET /"), [5, 0, b'G', b'E', b'T', b' ', b'/']);
        assert_eq!(response(&[2, 0, b'o', b'k', 0, 0]).unwrap(), b"ok");
    }

    #[test]
    fn a_reply_without_its_end_or_cut_mid_frame_is_an_error() {
        assert_eq!(response(&[2, 0, b'o', b'k']), Err("the bike computer's reply ended early".into()));
        assert_eq!(response(&[2, 0, b'o']), Err("the bike computer sent half a frame".into()));
    }
}
