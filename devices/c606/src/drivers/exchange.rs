//! The one exchange between the phone transports and the application. A
//! transport parses a request head, claims the exchange for it and then
//! serves it: the body moves from the peer into the inbox as the application
//! makes room by reading it, while the response the application writes into
//! the buffer moves out to the peer. One request is answered at a time; a
//! request that finds the exchange busy waits for it. Every wait is bounded,
//! and a peer that stops reading loses its request, which the application
//! sees as `request()` changing.
//!
//! Two transports feed it: TCP connections (`http`), one request each, and
//! the bonded phone's Bluetooth channel (`serve_channel`), request after
//! request in length-prefixed frames. The controller encrypts the channel's
//! link, and the Bluetooth driver opens a channel only on a link the bond
//! authenticated. The application says which transport it listens to, and a
//! request is claimed and presented only while it listens to the request's
//! own: a Bluetooth session never answers the network.
use core::cell::{Cell, RefCell};
use critical_section::Mutex;
use device_api::server::{Bond, Listen, Phone, PhoneLink, Request, Transport};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use firmware_services::http::{Head, Parse, parse};

/// Response bytes the application can queue ahead of the peer.
pub const BUFFER: usize = 4096;
/// Request body bytes held for the application to read.
pub const INBOX: usize = 4096;
/// Requests waiting for the exchange give up after this long.
const QUEUE_MS: u64 = 15_000;
/// A request head must arrive within this time once it has begun.
pub const HEAD_MS: u64 = 5_000;
/// The peer and the application must move a byte within this time.
const STALL_MS: u64 = 10_000;

struct Exchange {
    /// The bond and pairing window the application handed over.
    phone: Phone,
    /// A bond the driver made, until the application hands it back.
    fresh_bond: Option<Bond>,
    listening: Listen,
    /// Written by the Bluetooth driver, read by the application.
    link: PhoneLink,
    /// The request claimed; its `via` says which transport it came over.
    request: Option<Request>,
    next_id: u32,
    /// In external RAM, installed by the first transport.
    buffer: &'static mut [u8],
    queued: usize,
    /// Body bytes received and not yet read, in external RAM like `buffer`.
    inbox: &'static mut [u8],
    held: usize,
    finished: bool,
    /// The device answers trace requests: its downloads have their memory.
    traces: bool,
    /// The request handed to the device's trace downloads.
    handed: Option<u32>,
    /// The sync revision the application announced, offset by `salt`;
    /// `None` before it announced one.
    revision: Option<u32>,
    /// A ride holds what the phone would pull: no reminders.
    riding: bool,
    /// Drawn once per boot, so a restart moves the published revision.
    salt: Option<u32>,
}

static EXCHANGE: Mutex<RefCell<Exchange>> = Mutex::new(RefCell::new(Exchange {
    phone: Phone {
        bond: None,
        pairable: false,
    },
    fresh_bond: None,
    listening: Listen::Off,
    link: PhoneLink::Off,
    request: None,
    next_id: 1,
    buffer: &mut [],
    queued: 0,
    inbox: &mut [],
    held: 0,
    finished: false,
    traces: false,
    handed: None,
    revision: None,
    riding: false,
    salt: None,
}));

fn with<R>(f: impl FnOnce(&mut Exchange) -> R) -> R {
    critical_section::with(|cs| f(&mut EXCHANGE.borrow_ref_mut(cs)))
}

impl Exchange {
    /// The request claimed, while the application listens to its transport.
    fn heard(&self) -> Option<&Request> {
        self.request
            .as_ref()
            .filter(|r| self.listening == Listen::from(r.via))
    }

    /// The request the application is answering: claimed, heard and not
    /// finished.
    fn live(&self) -> Option<&Request> {
        self.heard().filter(|_| !self.finished)
    }

    fn answering(&self, id: u32) -> bool {
        self.live().is_some_and(|r| r.id == id)
    }

    /// Request `id` holds the exchange, finished or not, and is still heard.
    fn holds(&self, id: u32) -> bool {
        self.heard().is_some_and(|r| r.id == id)
    }
}

/// Give the exchange its buffers; the first transport to start does, and
/// later calls keep the first ones.
pub fn install(
    buffer: impl FnOnce() -> Option<&'static mut [u8]>,
    inbox: impl FnOnce() -> Option<&'static mut [u8]>,
) {
    with(|e| {
        if e.buffer.is_empty()
            && let Some(buffer) = buffer()
        {
            e.buffer = buffer;
        }
        if e.inbox.is_empty()
            && let Some(inbox) = inbox()
        {
            e.inbox = inbox;
        }
    });
}

/// Where the application listens.
pub fn listening() -> Listen {
    with(|e| e.listening)
}

/// The device hands over the bond and pairing window, once per pass. A
/// fresh bond the application now holds is no longer pending.
pub fn set_phone(phone: Phone) {
    with(|e| {
        if e.fresh_bond.is_some() && e.fresh_bond == phone.bond {
            e.fresh_bond = None;
        }
        e.phone = phone;
    });
}

/// What the Bluetooth driver follows: the application's bond, or the one it
/// just made while the application has not saved it yet.
pub fn phone() -> Phone {
    with(|e| Phone {
        bond: e.fresh_bond.or(e.phone.bond),
        pairable: e.phone.pairable,
    })
}

/// A bond the driver made that the application has not taken yet.
pub fn fresh_bond() -> Option<Bond> {
    with(|e| e.fresh_bond)
}

/// The Bluetooth driver completed an authenticated bond with a phone.
pub fn publish_bond(bond: Bond) {
    with(|e| e.fresh_bond = Some(bond));
}

/// The sync revision the Bluetooth driver publishes to the phone, once the
/// application announced one: the application's count of changes, offset
/// by this boot's salt.
pub fn revision() -> Option<u32> {
    with(|e| Some(e.revision?.wrapping_add(e.salt?)))
}

/// A ride holds what the phone would pull, as the application announced:
/// telling it again would wake it for nothing but the status.
pub fn riding() -> bool {
    with(|e| e.riding)
}

/// This boot's revision offset, from the radio's random numbers; only the
/// first takes.
pub fn salt_revision(salt: u32) {
    with(|e| {
        e.salt.get_or_insert(salt);
    });
}

/// The Bluetooth driver reports the phone's link.
pub fn set_link(link: PhoneLink) {
    with(|e| e.link = link);
}

/// The application side of the exchange.
pub struct Server;

impl device_api::server::Server for Server {
    fn listen(&mut self, on: Listen) {
        with(|e| e.listening = on);
    }
    fn request(&self) -> Option<Request> {
        with(|e| e.live().cloned())
    }
    fn read(&mut self, id: u32, out: &mut [u8]) -> usize {
        with(|e| {
            if !e.answering(id) {
                return 0;
            }
            let n = out.len().min(e.held);
            out[..n].copy_from_slice(&e.inbox[..n]);
            e.inbox.copy_within(n..e.held, 0);
            e.held -= n;
            n
        })
    }
    fn room(&self) -> usize {
        with(|e| {
            if e.live().is_some() {
                e.buffer.len() - e.queued
            } else {
                0
            }
        })
    }
    fn write(&mut self, id: u32, bytes: &[u8]) -> usize {
        with(|e| {
            if !e.answering(id) {
                return 0;
            }
            let n = bytes.len().min(e.buffer.len() - e.queued);
            e.buffer[e.queued..e.queued + n].copy_from_slice(&bytes[..n]);
            e.queued += n;
            n
        })
    }
    fn finish(&mut self, id: u32) {
        with(|e| {
            if e.answering(id) {
                e.finished = true;
            }
        });
    }
    fn link(&mut self) -> PhoneLink {
        with(|e| e.link)
    }
    fn announce(&mut self, revision: u32, held: bool) {
        with(|e| {
            e.revision = Some(revision);
            e.riding = held;
        });
    }
    fn answer_traces(&mut self, id: u32) -> bool {
        with(|e| {
            if e.traces && e.answering(id) {
                e.handed = Some(id);
            }
            e.traces
        })
    }
}

/// The device's trace downloads are in place: trace requests are theirs
/// to answer from now on.
pub fn answer_traces() {
    with(|e| e.traces = true);
}

/// The request the application handed to the device's trace downloads,
/// while it waits for its answer.
pub fn handed() -> Option<u32> {
    with(|e| e.handed.filter(|id| e.answering(*id)))
}

/// A peer's bytes in, as a transport receives them.
pub(crate) trait Rx {
    /// Some bytes into `out`; `None` once the peer closed or failed.
    async fn read(&mut self, out: &mut [u8]) -> Option<usize>;
}

/// Bytes out to a peer.
pub(crate) trait Tx {
    /// All of `bytes`, or false when the peer is gone.
    async fn write(&mut self, bytes: &[u8]) -> bool;
    /// The response is complete.
    async fn end(&mut self) -> bool {
        true
    }
}

/// Read until `head[..*used]` holds a whole request head, or a reason to
/// refuse it. `None` once the peer closed.
pub(crate) async fn read_head(
    rx: &mut impl Rx,
    head: &mut [u8],
    used: &mut usize,
) -> Option<Parse> {
    loop {
        match parse(&head[..*used]) {
            Parse::Incomplete if *used < head.len() => {}
            Parse::Incomplete => return Some(Parse::Refuse(431)),
            result => return Some(result),
        }
        *used += rx.read(&mut head[*used..]).await?;
    }
}

/// Answer a head the transport refuses, without the application.
pub(crate) async fn refuse(tx: &mut impl Tx, status: u16) {
    if let Some(head) = Head::new(status).length(0).finish() {
        let _ = tx.write(head.bytes()).await && tx.end().await;
    }
}

/// The exchange is this request's until dropped, so a transport that stops
/// early, or is cancelled, still releases it.
pub(crate) struct Claim {
    id: u32,
    /// Body bytes the peer still owes past those read with the head.
    owed: u32,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let id = self.id;
        with(|e| {
            if e.request.as_ref().is_some_and(|r| r.id == id) {
                e.request = None;
                e.queued = 0;
                e.held = 0;
                e.finished = false;
            }
        });
    }
}

/// Claim the exchange for `request` over `via`, waiting for an earlier one
/// to finish. `early` holds the bytes read with the head; those past the
/// declared body are not this request's. `None` when the application does
/// not listen to `via` or the wait ran out.
pub(crate) async fn claim(mut request: Request, early: &[u8], via: Transport) -> Option<Claim> {
    let deadline = Instant::now() + Duration::from_millis(QUEUE_MS);
    loop {
        let claimed = with(|e| {
            if e.listening != Listen::from(via) || request.body > 0 && e.inbox.is_empty() {
                return Some(None);
            }
            if e.request.is_some() {
                return None;
            }
            request.id = e.next_id;
            request.via = via;
            e.next_id = e.next_id.wrapping_add(1).max(1);
            e.queued = 0;
            e.finished = false;
            let early = &early[..early.len().min(request.body as usize).min(e.inbox.len())];
            e.inbox[..early.len()].copy_from_slice(early);
            e.held = early.len();
            let owed = request.body - early.len() as u32;
            let id = request.id;
            e.request = Some(request.clone());
            Some(Some(Claim { id, owed }))
        });
        match claimed {
            Some(result) => return result,
            None if Instant::now() >= deadline => return None,
            None => Timer::after_millis(5).await,
        }
    }
}

/// Whether request `id` still holds the exchange and is still heard.
fn holds(id: u32) -> bool {
    with(|e| e.holds(id))
}

/// Serve a claimed request: its body in and its response out, side by side,
/// until the application finished. Returns body bytes the peer still owes, so
/// a transport that keeps its stream can skip them, or `None` when the peer,
/// the application or the session went away first.
pub(crate) async fn respond(
    rx: &mut impl Rx,
    tx: &mut impl Tx,
    claim: Claim,
    into: &mut [u8],
    out: &mut [u8],
) -> Option<u32> {
    let id = claim.id;
    let active = Cell::new(Instant::now());
    let stalled = || active.get().elapsed().as_millis() > STALL_MS;
    let feed = async {
        let mut owed = claim.owed;
        // Until the application finished: the rest is no longer its.
        while owed > 0 && holds(id) && !with(|e| e.finished) {
            let room = with(|e| e.inbox.len() - e.held);
            let wanted = (owed as usize).min(room).min(into.len());
            if wanted == 0 {
                if stalled() {
                    return None;
                }
                Timer::after_millis(2).await;
                continue;
            }
            let n = with_timeout(
                Duration::from_millis(STALL_MS),
                rx.read(&mut into[..wanted]),
            )
            .await
            .ok()??;
            owed -= n as u32;
            with(|e| {
                if e.answering(id) {
                    e.inbox[e.held..e.held + n].copy_from_slice(&into[..n]);
                    e.held += n;
                }
            });
            active.set(Instant::now());
        }
        Some(owed)
    };
    let drain = async {
        loop {
            // Nothing more reaches a peer no longer heard, not even what
            // the application already queued.
            let Some((n, finished)) = with(|e| {
                if !e.holds(id) {
                    return None;
                }
                let n = e.queued.min(out.len());
                out[..n].copy_from_slice(&e.buffer[..n]);
                e.buffer.copy_within(n..e.queued, 0);
                e.queued -= n;
                Some((n, e.finished && e.queued == 0))
            }) else {
                return false;
            };
            if n > 0 {
                if !tx.write(&out[..n]).await {
                    return false;
                }
                active.set(Instant::now());
                continue;
            }
            if finished {
                return tx.end().await;
            }
            if stalled() {
                return false;
            }
            Timer::after_millis(2).await;
        }
    };
    let (owed, sent) = embassy_futures::join::join(feed, drain).await;
    drop(claim);
    owed.filter(|_| sent)
}

/// One SDU from a channel that carries them, such as an L2CAP channel.
pub(crate) trait ReceiveSdu {
    /// The next SDU into `sdu`, which holds the largest this side accepts;
    /// `None` once the channel closed.
    async fn receive(&mut self, sdu: &mut [u8]) -> Option<usize>;
}

/// One SDU out.
pub(crate) trait SendSdu {
    async fn send(&mut self, sdu: &[u8]) -> bool;
}

/// The channel's SDUs as one byte stream: their boundaries carry no meaning.
struct Bytes<'a, R> {
    rx: R,
    sdu: &'a mut [u8],
    at: usize,
    len: usize,
}

impl<R: ReceiveSdu> Bytes<'_, R> {
    async fn read(&mut self, out: &mut [u8]) -> Option<usize> {
        while self.at == self.len {
            self.len = self.rx.receive(self.sdu).await?.min(self.sdu.len());
            self.at = 0;
        }
        let n = out.len().min(self.len - self.at);
        out[..n].copy_from_slice(&self.sdu[self.at..self.at + n]);
        self.at += n;
        Some(n)
    }

    async fn exact(&mut self, out: &mut [u8]) -> Option<()> {
        let mut at = 0;
        while at < out.len() {
            at += self.read(&mut out[at..]).await?;
        }
        Some(())
    }
}

/// The phone's requests: the bytes of its frames, each a `u16` little-endian
/// length and that many bytes, joined in order.
struct Unframed<'a, R> {
    bytes: Bytes<'a, R>,
    /// Bytes of the current frame not read yet.
    left: usize,
}

impl<R: ReceiveSdu> Rx for Unframed<'_, R> {
    async fn read(&mut self, out: &mut [u8]) -> Option<usize> {
        while self.left == 0 {
            let mut length = [0; 2];
            self.bytes.exact(&mut length).await?;
            self.left = usize::from(u16::from_le_bytes(length));
        }
        let wanted = out.len().min(self.left);
        let n = self.bytes.read(&mut out[..wanted]).await?;
        self.left -= n;
        Some(n)
    }
}

/// Pass over `count` bytes, such as a refused request's body.
async fn skip(rx: &mut impl Rx, mut count: u32, scratch: &mut [u8]) -> Option<()> {
    while count > 0 {
        let wanted = (count as usize).min(scratch.len());
        let n = with_timeout(
            Duration::from_millis(STALL_MS),
            rx.read(&mut scratch[..wanted]),
        )
        .await
        .ok()??;
        count -= n as u32;
    }
    Some(())
}

/// Responses as frames, one per SDU; an empty frame ends a response.
struct Framed<'a, S> {
    tx: S,
    /// One SDU: the frame's length, then its bytes.
    frame: &'a mut [u8],
    stall: Duration,
    /// A frame waited `stall` to go: the phone stopped reading.
    stalled: bool,
}

impl<S: SendSdu> Framed<'_, S> {
    async fn send(&mut self, length: usize) -> bool {
        self.frame[..2].copy_from_slice(&(length as u16).to_le_bytes());
        match with_timeout(self.stall, self.tx.send(&self.frame[..2 + length])).await {
            Ok(sent) => sent,
            Err(_) => {
                self.stalled = true;
                false
            }
        }
    }
}

impl<S: SendSdu> Tx for Framed<'_, S> {
    async fn write(&mut self, bytes: &[u8]) -> bool {
        for part in bytes.chunks(self.frame.len() - 2) {
            self.frame[2..2 + part.len()].copy_from_slice(part);
            if !self.send(part.len()).await {
                return false;
            }
        }
        true
    }
    async fn end(&mut self) -> bool {
        self.send(0).await
    }
}

/// Working memory for one channel, in external RAM on the device.
pub(crate) struct ChannelBuffers<'a> {
    /// At least the SDU size this side accepts.
    pub sdu: &'a mut [u8],
    pub head: &'a mut [u8],
    pub into: &'a mut [u8],
    pub out: &'a mut [u8],
}

/// How a channel ended, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The phone closed it, or the session or a response ended it.
    Closed,
    /// A frame waited the stall bound for credit: the phone stopped reading.
    Stalled,
}

/// Serve the bonded phone's channel, request after request, until it
/// closes, a response cannot complete, or a frame waits `stall` to go.
/// While the session listens elsewhere each request gets 503. A quiet
/// channel is served for as long as it stays open. `piece` is the largest
/// SDU both sides take.
pub(crate) async fn serve_channel(
    rx: impl ReceiveSdu,
    tx: impl SendSdu,
    piece: usize,
    buffers: ChannelBuffers<'_>,
    stall: Duration,
) -> Ended {
    let ChannelBuffers {
        sdu,
        head,
        into,
        out,
    } = buffers;
    let mut rx = Unframed {
        bytes: Bytes {
            rx,
            sdu,
            at: 0,
            len: 0,
        },
        left: 0,
    };
    let (frame, out) = out.split_at_mut(piece.clamp(3, out.len() / 2));
    let mut tx = Framed {
        tx,
        frame,
        stall,
        stalled: false,
    };
    serve_requests(&mut rx, &mut tx, head, into, out).await;
    if tx.stalled {
        Ended::Stalled
    } else {
        Ended::Closed
    }
}

async fn serve_requests(
    rx: &mut impl Rx,
    tx: &mut impl Tx,
    head: &mut [u8],
    into: &mut [u8],
    out: &mut [u8],
) {
    let mut used = 0;
    loop {
        if used == 0 {
            // Between requests the phone may stay quiet for as long as it
            // keeps the channel.
            let Some(n) = rx.read(head).await else {
                return;
            };
            used = n;
        }
        let parsed = with_timeout(
            Duration::from_millis(HEAD_MS),
            read_head(rx, head, &mut used),
        )
        .await;
        let (request, length) = match parsed {
            Ok(Some(Parse::Request { request, head })) => (request, head),
            Ok(Some(Parse::Refuse(status))) => {
                // Where this request ends is unknown: close the channel.
                refuse(tx, status).await;
                return;
            }
            _ => return,
        };
        let declared = request.body;
        let body = (used - length).min(declared as usize);
        let owed = match claim(request, &head[length..length + body], Transport::Bluetooth).await {
            Some(claim) => match respond(rx, tx, claim, into, out).await {
                Some(owed) => owed,
                None => return,
            },
            None => {
                refuse(tx, 503).await;
                declared - body as u32
            }
        };
        if skip(rx, owed, into).await.is_none() {
            return;
        }
        // Bytes after this request start the next one.
        head.copy_within(length + body..used, 0);
        used -= length + body;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use device_api::server::Server as _;
    use std::boxed::Box;
    use std::collections::VecDeque;
    use std::format;
    use std::rc::Rc;
    use std::string::String;
    use std::vec::Vec;

    /// Tests share the one exchange.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Bytes in each of the phone's frames.
    const PHONE_FRAME: usize = 100;
    /// The stall bound the tests serve with.
    const IDLE: Duration = Duration::from_millis(300);

    /// Both ends of a fake L2CAP channel: SDUs the phone sent that are not
    /// read yet, and SDUs the device sent.
    #[derive(Default)]
    struct Wire {
        incoming: VecDeque<Vec<u8>>,
        sent: Vec<Vec<u8>>,
        closed: bool,
        /// The phone stopped reading: the device's SDUs wait for credit.
        stuck: bool,
    }

    #[derive(Clone, Default)]
    struct Channel(Rc<RefCell<Wire>>);

    impl ReceiveSdu for Channel {
        async fn receive(&mut self, sdu: &mut [u8]) -> Option<usize> {
            loop {
                {
                    let mut wire = self.0.borrow_mut();
                    if let Some(next) = wire.incoming.pop_front() {
                        sdu[..next.len()].copy_from_slice(&next);
                        return Some(next.len());
                    }
                    if wire.closed {
                        return None;
                    }
                }
                Timer::after_millis(1).await;
            }
        }
    }

    impl SendSdu for Channel {
        async fn send(&mut self, sdu: &[u8]) -> bool {
            while self.0.borrow().stuck {
                Timer::after_millis(1).await;
            }
            self.0.borrow_mut().sent.push(sdu.to_vec());
            true
        }
    }

    /// One frame of `bytes`: its `u16` little-endian length, then them.
    fn frame(bytes: &[u8]) -> Vec<u8> {
        let mut framed = (bytes.len() as u16).to_le_bytes().to_vec();
        framed.extend_from_slice(bytes);
        framed
    }

    impl Channel {
        /// The phone frames `bytes` and writes them in SDUs of at most
        /// `piece`, so a frame may span SDUs and an SDU hold frames.
        fn write(&self, bytes: &[u8], piece: usize) {
            let stream: Vec<u8> = bytes.chunks(PHONE_FRAME).flat_map(frame).collect();
            self.0
                .borrow_mut()
                .incoming
                .extend(stream.chunks(piece).map(<[u8]>::to_vec));
        }

        /// Wait for the next whole response; panics on an SDU that is not
        /// one frame of at most `piece` bytes.
        async fn response(&self, piece: usize) -> String {
            loop {
                if let Some(response) = self.take_response(piece) {
                    return response;
                }
                Timer::after_millis(1).await;
            }
        }

        fn take_response(&self, piece: usize) -> Option<String> {
            let wire = &mut *self.0.borrow_mut();
            let end = wire.sent.iter().position(|sdu| sdu[..] == [0, 0])?;
            let mut bytes = Vec::new();
            for sdu in wire.sent.drain(..=end) {
                assert!(sdu.len() <= piece, "an SDU of {} bytes", sdu.len());
                let length = u16::from_le_bytes([sdu[0], sdu[1]]) as usize;
                assert_eq!(sdu.len(), 2 + length, "one frame per SDU");
                bytes.extend_from_slice(&sdu[2..]);
            }
            Some(String::from_utf8(bytes).unwrap())
        }
    }

    /// The application: answers each request with its method, path, the body
    /// it read and filler, except `/refuse`, answered without reading.
    async fn application() {
        let mut server = Server;
        let mut answered = 0;
        loop {
            Timer::after_millis(1).await;
            let Some(request) = server.request().filter(|r| r.id != answered) else {
                continue;
            };
            answered = request.id;
            assert_eq!(request.via, Transport::Bluetooth);
            let mut body = Vec::new();
            while request.path != "/refuse" && body.len() < request.body as usize {
                let mut piece = [0; 64];
                let n = server.read(request.id, &mut piece);
                body.extend_from_slice(&piece[..n]);
                Timer::after_millis(1).await;
            }
            let text = format!(
                "{:?} {} {} {}",
                request.method,
                request.path,
                String::from_utf8(body).unwrap(),
                "x".repeat(300)
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{text}",
                text.len()
            );
            let mut at = 0;
            while at < response.len() {
                at += server.write(request.id, &response.as_bytes()[at..]);
                Timer::after_millis(1).await;
            }
            server.finish(request.id);
        }
    }

    fn leak(size: usize) -> &'static mut [u8] {
        Box::leak(std::vec![0; size].into_boxed_slice())
    }

    fn buffers() -> ChannelBuffers<'static> {
        ChannelBuffers {
            sdu: leak(512),
            head: leak(firmware_services::http::MAX_HEAD),
            into: leak(512),
            out: leak(512 + 256),
        }
    }

    /// Serve `channel` with an SDU limit of `piece` while `phone` runs; how
    /// the channel ended.
    fn run_with(
        channel: &Channel,
        piece: usize,
        listen: Listen,
        phone: impl Future<Output = ()>,
    ) -> Ended {
        install(|| Some(leak(BUFFER)), || Some(leak(INBOX)));
        Server.listen(listen);
        let device = serve_channel(channel.clone(), channel.clone(), piece, buffers(), IDLE);
        let phone = async {
            phone.await;
            channel.0.borrow_mut().closed = true;
        };
        let served = embassy_futures::select::select(
            embassy_futures::join::join(device, phone),
            application(),
        );
        let served = embassy_futures::block_on(with_timeout(Duration::from_secs(10), served));
        let Ok(embassy_futures::select::Either::First((ended, ()))) = served else {
            unreachable!("the application serves until the channel ends");
        };
        assert!(Server.request().is_none(), "the exchange is free again");
        ended
    }

    fn run(channel: &Channel, piece: usize, phone: impl Future<Output = ()>) -> Ended {
        run_with(channel, piece, Listen::Bluetooth, phone)
    }

    /// Serve `channel` while `phone` runs and then leaves it open, as an app
    /// that went away does; how the channel ended, or `None` when it was
    /// still served three seconds on.
    fn serve_left_open(channel: &Channel, phone: impl Future<Output = ()>) -> Option<Ended> {
        install(|| Some(leak(BUFFER)), || Some(leak(INBOX)));
        Server.listen(Listen::Bluetooth);
        let device = serve_channel(channel.clone(), channel.clone(), 64, buffers(), IDLE);
        let phone = async {
            phone.await;
            core::future::pending::<()>().await;
        };
        use embassy_futures::select::{Either, select};
        let served = select(device, Timer::after_secs(3));
        match embassy_futures::block_on(select(
            served,
            embassy_futures::join::join(phone, application()),
        )) {
            Either::First(Either::First(ended)) => Some(ended),
            Either::First(Either::Second(())) => None,
            Either::Second(_) => unreachable!("the phone and the application never end"),
        }
    }

    fn get(path: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: vana\r\n\r\n").into_bytes()
    }

    fn body_of(response: &str) -> &str {
        response.split_once("\r\n\r\n").unwrap().1
    }

    #[test]
    fn a_request_split_across_sdus_is_answered_in_frames_and_the_channel_takes_the_next() {
        let _serial = SERIAL.lock();
        let channel = Channel::default();
        let ended = run(&channel, 40, async {
            channel.write(&get("/api/status"), 7);
            let first = channel.response(40).await;
            assert!(first.starts_with("HTTP/1.1 200 OK\r\n"), "{first}");
            let body = body_of(&first);
            assert!(body.starts_with("Get /api/status "), "{body}");
            assert_eq!(body.len(), 300 + "Get /api/status  ".len());
            channel.write(&get("/api/workouts"), 61);
            let second = channel.response(40).await;
            assert!(
                body_of(&second).starts_with("Get /api/workouts "),
                "{second}"
            );
        });
        assert_eq!(ended, Ended::Closed);
    }

    #[test]
    fn a_body_split_across_sdus_reaches_the_application_and_the_next_request_follows_it() {
        let _serial = SERIAL.lock();
        let channel = Channel::default();
        run(&channel, 122, async {
            let mut bytes =
                b"PUT /api/wifi HTTP/1.1\r\nContent-Length: 35\r\n\r\n{\"ssid\":\"home\",\"password\":\"secret\"}"
                    .to_vec();
            bytes.extend_from_slice(&get("/api/status"));
            channel.write(&bytes, 9);
            let put = channel.response(122).await;
            assert!(
                body_of(&put).starts_with(r#"Put /api/wifi {"ssid":"home","password":"secret"} "#),
                "{put}"
            );
            let next = channel.response(122).await;
            assert!(body_of(&next).starts_with("Get /api/status "), "{next}");
        });
    }

    /// Frame boundaries carry no meaning: empty frames and a request head
    /// cut mid-line between frames read as the one request.
    #[test]
    fn frames_are_joined_whatever_their_lengths() {
        let _serial = SERIAL.lock();
        let channel = Channel::default();
        run(&channel, 64, async {
            let request = get("/api/status");
            let (a, b) = request.split_at(5);
            let stream = [frame(&[]), frame(a), frame(&[]), frame(b)].concat();
            channel.0.borrow_mut().incoming.push_back(stream);
            let answer = channel.response(64).await;
            assert!(body_of(&answer).starts_with("Get /api/status "), "{answer}");
        });
    }

    #[test]
    fn a_body_the_application_never_reads_is_passed_over() {
        let _serial = SERIAL.lock();
        let channel = Channel::default();
        run(&channel, 64, async {
            let body = "b".repeat(5000);
            let put = format!("PUT /refuse HTTP/1.1\r\nContent-Length: 5000\r\n\r\n{body}");
            channel.write(put.as_bytes(), 100);
            let refused = channel.response(64).await;
            assert!(body_of(&refused).starts_with("Put /refuse  "), "{refused}");
            channel.write(&get("/api/activities"), 100);
            let next = channel.response(64).await;
            assert!(body_of(&next).starts_with("Get /api/activities "), "{next}");
        });
    }

    /// A TCP request is the application's only while it listens to the
    /// network: once it listens to Bluetooth, the request is gone rather
    /// than answered as the phone's.
    #[test]
    fn a_network_request_is_presented_only_while_the_network_is_listened_to() {
        let _serial = SERIAL.lock();
        install(|| Some(leak(BUFFER)), || Some(leak(INBOX)));
        Server.listen(Listen::Network);
        let request = Request::new(device_api::server::Method::Put);
        let claim = embassy_futures::block_on(claim(request, &[], Transport::Network)).unwrap();
        assert_eq!(Server.request().map(|r| r.via), Some(Transport::Network));
        Server.listen(Listen::Bluetooth);
        assert_eq!(Server.request(), None);
        assert_eq!(Server.room(), 0);
        assert_eq!(Server.write(claim.id, b"HTTP/1.1 204"), 0);
        drop(claim);
    }

    /// The session leaving Bluetooth cuts the phone's request in flight: it
    /// is gone from the application, and nothing more is answered on the
    /// channel.
    #[test]
    fn a_session_that_leaves_bluetooth_cuts_the_phone_s_request() {
        let _serial = SERIAL.lock();
        let channel = Channel::default();
        let ended = run(&channel, 64, async {
            channel.write(&get("/api/status"), 64);
            channel.response(64).await;
            let head = b"PUT /api/workouts HTTP/1.1\r\nContent-Length: 5000\r\n\r\n";
            channel.write(head, 64);
            while Server.request().is_none() {
                Timer::after_millis(1).await;
            }
            Server.listen(Listen::Network);
            assert_eq!(Server.request(), None, "the phone's request is gone");
            channel.write(&std::vec![b'b'; 5000], 64);
            channel.write(&get("/api/status"), 64);
            Timer::after_millis(100).await;
            assert!(channel.0.borrow().sent.is_empty(), "nothing answered");
        });
        assert_eq!(ended, Ended::Closed);
    }

    #[test]
    fn a_ride_s_hold_is_what_the_application_announced_last() {
        let _serial = SERIAL.lock();
        Server.announce(3, true);
        assert!(riding());
        Server.announce(4, false);
        assert!(!riding());
    }

    /// A phone between passes may keep its channel quiet as long as it
    /// likes: silence is normal, and only the phone or the link ends it.
    #[test]
    fn a_quiet_channel_stays_served() {
        let _serial = SERIAL.lock();
        let channel = Channel::default();
        let ended = serve_left_open(&channel, async {
            channel.write(&get("/api/status"), 64);
            channel.response(64).await;
        });
        assert_eq!(ended, None, "a quiet channel was cut");
    }

    /// The phone stopped reading in the middle of a response, so the
    /// device's frames wait for credit that never comes.
    #[test]
    fn a_channel_whose_phone_stopped_reading_ends() {
        let _serial = SERIAL.lock();
        let channel = Channel::default();
        let ended = serve_left_open(&channel, async {
            channel.0.borrow_mut().stuck = true;
            channel.write(&get("/api/status"), 64);
        });
        assert_eq!(
            ended,
            Some(Ended::Stalled),
            "the channel outlived the phone that stopped reading"
        );
    }

    /// While the session listens on the network each of the phone's
    /// requests gets 503, until the session listens on Bluetooth again.
    #[test]
    fn a_phone_s_requests_get_503_while_the_session_listens_elsewhere() {
        let _serial = SERIAL.lock();
        let channel = Channel::default();
        let ended = run_with(&channel, 64, Listen::Network, async {
            channel.write(&get("/api/status"), 64);
            let refused = channel.response(64).await;
            assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
            Server.listen(Listen::Bluetooth);
            channel.write(&get("/api/status"), 64);
            let answered = channel.response(64).await;
            assert!(answered.starts_with("HTTP/1.1 200 OK\r\n"), "{answered}");
        });
        assert_eq!(ended, Ended::Closed);
    }
}
