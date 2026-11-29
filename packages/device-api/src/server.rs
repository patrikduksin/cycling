//! A local HTTP server's exchange with the application that answers it, and
//! the soft access point phones join to reach it.
//!
//! The transport owns sockets, framing and timeouts and presents one parsed
//! request at a time. A request's body, if any, arrives in pieces the
//! application reads as they come; the transport never holds it whole. The
//! application answers by writing the whole response, head included, in
//! bounded pieces whenever there is room, then finishes it. A TCP transport
//! closes the connection after each response; a phone's Bluetooth channel
//! stays open for its next request.

use crate::capability::capability;

/// Request methods the transport recognizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Delete,
    Put,
    Post,
    Options,
}

/// A parsed request head. Text that does not fit is refused by the transport
/// (path) or cut (query).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Distinguishes this request from the next one on any connection.
    pub id: u32,
    pub method: Method,
    pub path: heapless::String<96>,
    pub query: heapless::String<96>,
    /// From an `X-Session` header, a `vana` cookie or the `t` query value.
    pub session: heapless::String<32>,
    /// The client accepts gzip content encoding.
    pub gzip: bool,
    /// Body bytes the client declared, within the transport's cap; zero
    /// without a body.
    pub body: u32,
    /// What the request came over. The transport sets it, as it sets `id`,
    /// when it presents the request, and presents it only while the
    /// application listens there.
    pub via: Transport,
}

impl Request {
    pub fn new(method: Method) -> Self {
        Self {
            id: 0,
            method,
            path: heapless::String::new(),
            query: heapless::String::new(),
            session: heapless::String::new(),
            gzip: false,
            body: 0,
            via: Transport::Network,
        }
    }
}

/// What a request came over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transport {
    /// TCP: anyone on the access point or the home network.
    #[default]
    Network,
    /// The paired phone's channel, sealed with the pairing's key.
    Bluetooth,
}

impl From<Transport> for Listen {
    fn from(via: Transport) -> Self {
        match via {
            Transport::Network => Self::Network,
            Transport::Bluetooth => Self::Bluetooth,
        }
    }
}

/// Where the server takes requests from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Listen {
    /// Nothing is reachable.
    #[default]
    Off,
    /// TCP on the access point and the home network.
    Network,
    /// The paired phone's Bluetooth channel and nothing else: every request
    /// the server presents while it listens here came over that channel,
    /// sealed with the pairing's key. The link itself does not depend on it:
    /// the device advertises and holds the link whenever it holds a pairing.
    Bluetooth,
}

/// The one phone this device is paired with: the id it advertises, so the
/// phone tells its own device apart, and the key that seals the link. A new
/// pairing replaces the old, so the phone before it stops working.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pairing {
    pub id: [u8; 4],
    pub key: [u8; 32],
}

impl core::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Pairing")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// The bonded phone's keys as the Bluetooth stack stores them: identity
/// address and kind, IRK, LTK and security level. Opaque to the
/// application: the shell persists the bytes and the device's driver
/// encodes them. Debug redacts them, and a redacting trace zeroes them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Bond(pub [u8; Bond::BYTES]);

impl Bond {
    pub const BYTES: usize = 41;
}

impl core::fmt::Debug for Bond {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Bond(..)")
    }
}

/// What the application hands the phone's transport every pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Phone {
    /// The one bonded phone, or none.
    pub bond: Option<Bond>,
    /// The pairing window: no bond, or the rider asked to pair a new phone.
    /// Outside it the device refuses every pairing.
    pub pairable: bool,
}

/// The paired phone's Bluetooth link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhoneLink {
    /// Not advertising: no pairing, or the radio is suspended or still
    /// starting.
    #[default]
    Off,
    Advertising,
    /// A phone is pairing: the device shows these six digits while it
    /// confirms them by itself.
    Confirming {
        digits: u32,
    },
    /// A phone holds the link.
    Connected,
    /// The radio could not start; no phone can reach it this boot.
    Failed,
    /// This device has no Bluetooth.
    Unsupported,
}

impl PhoneLink {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Advertising => "advertising",
            Self::Confirming { .. } => "confirming",
            Self::Connected => "connected",
            Self::Failed => "failed",
            Self::Unsupported => "unsupported",
        }
    }
}

/// The application side of a local HTTP server.
#[capability(id = 15)]
pub trait Server {
    /// Accept requests from `on`. Off by default: nothing is reachable until
    /// the application opens a session.
    #[request(refreshes, repeats)]
    fn listen(&mut self, on: Listen);
    /// The request waiting for an answer. It stays until `finish`, or until
    /// the peer goes away, after which it is `None` (or the next request,
    /// with another id) and writes for it are dropped.
    #[observe(redact)]
    fn request(&self) -> Option<Request>;
    /// Move body bytes of request `id` that have arrived into `out`; returns
    /// how many. Zero while none are waiting, once the whole body was read,
    /// or once that request is gone. A body is read in order, exactly once.
    #[take(refreshes)]
    fn read(&mut self, id: u32, #[out] out: &mut [u8]) -> usize;
    /// Bytes that `write` accepts now.
    #[observe]
    fn room(&self) -> usize;
    /// Queue response bytes for request `id`; returns how many were taken,
    /// zero once that request is gone.
    #[sink(refreshes)]
    fn write(&mut self, id: u32, #[input] bytes: &[u8]) -> usize;
    /// The response to request `id` is complete.
    #[request(refreshes)]
    fn finish(&mut self, id: u32);
    /// The link of the pairing the device was handed, while it holds one.
    #[take]
    fn link(&mut self) -> PhoneLink;
    /// Hand request `id`, for `/api/traces` or a file in it, to the device,
    /// which answers it in full from its own stored traces: the
    /// application writes nothing more for it. The traces' bytes never
    /// pass through the application, so the trace being recorded does not
    /// carry them. False when the device keeps no traces.
    #[request(refreshes)]
    fn answer_traces(&mut self, id: u32) -> bool;
    /// What the paired phone pulls (rides, traces, the workout) last
    /// changed at `revision`, which counts the changes this boot. The
    /// device publishes it for the phone to read and be told of while it
    /// holds the link, offset by a random number of its own each boot, so
    /// the phone syncs when it moves or the device restarts and stays quiet
    /// while it does not. While `held`, a ride holds what the phone would
    /// pull: the device does not remind the phone of a revision it has not
    /// taken, since nothing but the status would answer it.
    #[request(refreshes, repeats)]
    fn announce(&mut self, revision: u32, held: bool);
    /// A bond the device completed with a phone that the application does
    /// not hold yet. The device offers it until the application hands it
    /// back as its bond, then never again. A redacting trace records it
    /// with every byte zero.
    #[take(redact)]
    fn bond(&mut self) -> Option<Bond>;
}

/// Soft access point settings. The password is WPA2-Personal, 8 to 63 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessPointConfig {
    pub ssid: crate::connectivity::Text<32>,
    pub password: crate::connectivity::Text<63>,
}

/// What the access point is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccessPointState {
    #[default]
    Off,
    Starting,
    /// Beaconing; `clients` stations are associated.
    Up {
        clients: u8,
    },
    Stopping,
    /// It could not start or stop; the radio stays in an uncertain state.
    Failed,
    /// This device has no access point.
    Unsupported,
}

impl AccessPointState {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Starting => "starting",
            Self::Up { .. } => "up",
            Self::Stopping => "stopping",
            Self::Failed => "failed",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Where a local server can be reached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reach {
    /// The access point's own address while it is up.
    pub access_point: Option<[u8; 4]>,
    /// The station's address on a home network while it has one.
    pub station: Option<[u8; 4]>,
}

/// A soft access point that takes the radio from the station while it is up.
/// Requests are accepted, not completed: read `state` for the outcome.
#[capability(id = 14)]
pub trait AccessPoint {
    #[request(refreshes, redact)]
    fn start(&mut self, config: AccessPointConfig) -> Result<(), crate::observation::Error>;
    #[request(refreshes)]
    fn stop(&mut self) -> Result<(), crate::observation::Error>;
    #[observe]
    fn state(&self) -> AccessPointState;
    #[observe]
    fn reach(&self) -> Reach;
    /// Hardware random words for passwords and tokens; 0 without a source.
    #[take(redact)]
    fn entropy(&mut self) -> u32;
}
