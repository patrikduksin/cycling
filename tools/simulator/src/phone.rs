//! The phone companion's radio and transport, simulated: an access point
//! that comes up at once, phones that join when a scenario says so, and a
//! server that takes one request at a time from the scenario and hands its
//! body over in pieces, as the device's transport does. Listening on
//! Bluetooth advertises at once. Secrets come from a fixed sequence, so
//! screens are deterministic.
use device_api::server::{
    AccessPoint, AccessPointConfig, AccessPointState, Listen, Method, PhoneLink, Reach, Request,
    Server, Transport,
};
use firmware_services::trace::download::{Downloads, Recording};
use firmware_services::trace::spool::{Card, File};

/// Body bytes the device's transport holds for the application at a time.
const INBOX: usize = 4096;

#[derive(Default)]
pub struct SimServer {
    pub listening: Listen,
    pub phone_on: bool,
    pub confirming: Option<u32>,
    /// A new bond, offered to VANA until it hands it back, as the device's
    /// exchange does.
    pub bond: Option<device_api::server::Bond>,
    /// The sync revision VANA last announced for the phone.
    pub revision: Option<u32>,
    exchange: Option<Exchange>,
    next_id: u32,
    /// The request handed to the device's trace downloads, which answer
    /// it as the C606's composition does.
    handed: Option<u32>,
    downloads: Option<Box<Downloads>>,
}

struct Exchange {
    request: Request,
    body: Vec<u8>,
    read: usize,
    response: Vec<u8>,
    finished: bool,
}

impl SimServer {
    /// What VANA hands the phone's transport before each pass: the new bond
    /// is offered until VANA hands it back.
    pub fn set_phone(&mut self, phone: device_api::server::Phone) {
        if self.bond.is_some() && self.bond == phone.bond {
            self.bond = None;
        }
    }

    /// A phone's request, answered over the next service steps.
    pub fn ask(&mut self, method: Method, path: &str, session: &str, body: &[u8]) {
        self.next_id += 1;
        let mut request = Request::new(method);
        request.id = self.next_id;
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        request.path.push_str(path).expect("a short path");
        request.query.push_str(query).expect("a short query");
        request.session.push_str(session).expect("a session token");
        request.body = u32::try_from(body.len()).expect("a body under 4 GB");
        request.via = match self.listening {
            Listen::Bluetooth => Transport::Bluetooth,
            Listen::Off | Listen::Network => Transport::Network,
        };
        self.exchange = Some(Exchange {
            request,
            body: body.to_vec(),
            read: 0,
            response: Vec::new(),
            finished: false,
        });
    }

    /// The request handed to the trace downloads, while it waits for its
    /// answer.
    fn handed(&self) -> Option<u32> {
        let current = self.exchange.as_ref().filter(|e| !e.finished)?;
        self.handed.filter(|id| *id == current.request.id)
    }

    /// Answer the trace request VANA handed over, from the card read
    /// unrecorded, as the C606's composition does after its drain.
    pub(crate) fn serve_traces(
        &mut self,
        file: &File,
        bulk: &crate::bulk::SimBulk,
        card: Card,
        now: u64,
    ) {
        let mut sector = [0u8; device_api::bulk::SECTOR_SIZE];
        let handed = self.handed();
        let mut downloads = self.downloads.take().unwrap_or_default();
        let recording = Recording::of(file);
        downloads.serve(
            self,
            handed,
            &mut bulk.host(),
            recording,
            card,
            now,
            &mut sector,
        );
        self.downloads = Some(downloads);
    }

    /// The whole response, once the device finished it.
    pub fn response(&self) -> Option<&[u8]> {
        self.exchange
            .as_ref()
            .filter(|e| e.finished)
            .map(|e| e.response.as_slice())
    }

    fn current(&mut self, id: u32) -> Option<&mut Exchange> {
        self.exchange
            .as_mut()
            .filter(|e| !e.finished && e.request.id == id)
    }
}

impl Server for SimServer {
    fn listen(&mut self, on: Listen) {
        self.listening = on;
    }
    fn request(&self) -> Option<Request> {
        self.exchange
            .as_ref()
            .filter(|e| !e.finished && self.listening == Listen::from(e.request.via))
            .map(|e| e.request.clone())
    }
    fn read(&mut self, id: u32, out: &mut [u8]) -> usize {
        let Some(exchange) = self.current(id) else {
            return 0;
        };
        let n = out
            .len()
            .min(INBOX)
            .min(exchange.body.len() - exchange.read);
        out[..n].copy_from_slice(&exchange.body[exchange.read..exchange.read + n]);
        exchange.read += n;
        n
    }
    fn room(&self) -> usize {
        // The phone reads as fast as the device writes.
        if self.exchange.as_ref().is_some_and(|e| !e.finished) {
            4096
        } else {
            0
        }
    }
    fn write(&mut self, id: u32, bytes: &[u8]) -> usize {
        let Some(exchange) = self.current(id) else {
            return 0;
        };
        exchange.response.extend_from_slice(bytes);
        bytes.len()
    }
    fn finish(&mut self, id: u32) {
        if let Some(exchange) = self.current(id) {
            exchange.finished = true;
        }
    }
    fn answer_traces(&mut self, id: u32) -> bool {
        if self.current(id).is_some() {
            self.handed = Some(id);
        }
        true
    }
    fn announce(&mut self, revision: u32, _: bool) {
        self.revision = Some(revision);
    }
    fn bond(&mut self) -> Option<device_api::server::Bond> {
        self.bond
    }
    fn link(&mut self) -> PhoneLink {
        if let Some(digits) = self.confirming {
            return PhoneLink::Confirming { digits };
        }
        match (self.listening, self.phone_on) {
            (Listen::Bluetooth, true) => PhoneLink::Connected,
            (Listen::Bluetooth, false) => PhoneLink::Advertising,
            _ => PhoneLink::Off,
        }
    }
}

#[derive(Default)]
pub struct SimAccessPoint {
    pub config: Option<AccessPointConfig>,
    /// Phones holding a lease.
    pub clients: u8,
    pub stops: u32,
    word: u32,
}

impl AccessPoint for SimAccessPoint {
    fn start(&mut self, config: AccessPointConfig) -> Result<(), device_api::observation::Error> {
        self.config = Some(config);
        Ok(())
    }
    fn stop(&mut self) -> Result<(), device_api::observation::Error> {
        self.config = None;
        self.clients = 0;
        self.stops += 1;
        Ok(())
    }
    fn state(&self) -> AccessPointState {
        match self.config {
            Some(_) => AccessPointState::Up {
                clients: self.clients,
            },
            None => AccessPointState::Off,
        }
    }
    fn reach(&self) -> Reach {
        Reach {
            access_point: self.config.map(|_| [192, 168, 4, 1]),
            station: None,
        }
    }
    fn entropy(&mut self) -> u32 {
        self.word = self
            .word
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        self.word
    }
}
