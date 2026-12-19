//! Card rides the phone holds leave the device's lists once three newer
//! card rides are kept, by a confirmation that quotes the newest export's
//! receipt and CRC; the log keeps their records, and internal rides stay.
use super::phone::{Radio2, Transport, attach};
use super::*;
use crate::screens::workout::Page;
use device_api::server::{Bond, Method, PhoneLink};
use std::string::{String, ToString};
use vana_domain::kept::on_phone;
use vana_domain::sensors::ant::device_type::HEART_RATE;
use vana_domain::testing::Region;

const BOND: Bond = Bond([0x5a; Bond::BYTES]);
/// The clock a FIT download of an undated ride asks for.
const START: &str = "start=1700000000";
const HEART_72: [u8; 8] = [0, 0, 0, 0, 0, 0, 1, 72];

/// A device with a card, and the paired phone connected over Bluetooth.
struct Bench {
    runtime: Runtime,
    journal: Journal,
    card: Region,
    sensors: Radio,
    transport: Transport,
    ap: Radio2,
    now: u64,
}

/// One download the phone kept: the ride's id, its receipt and its CRC.
struct Kept {
    id: String,
    receipt: Option<u32>,
    crc: u16,
}

impl Bench {
    /// A card with FILES formatted; with `init`, its ride log initialized
    /// too, so rides record on the card.
    fn new(init: bool) -> Self {
        let mut bench = Self {
            runtime: booted(Profile::HeartRate),
            journal: Journal::erased(),
            card: vana_domain::testing::formatted(),
            sensors: Radio::new(),
            transport: Transport::default(),
            ap: Radio2::default(),
            now: 0,
        };
        bench.sensors.connected(HEART_RATE, 0);
        bench.scan();
        if init {
            assert_eq!(bench.command("RIDE BULK INIT"), "ACCEPTED");
            while bench.runtime.ride.bulk().status() != vana_domain::ride::log::Status::Ready {
                bench.tick();
            }
            bench.command("RIDE BULK STATUS");
        }
        attach(&mut bench.runtime);
        bench
    }

    fn scan(&mut self) {
        use vana_domain::ride::log::Status;
        while self.runtime.ride.internal().status() == Status::Scanning
            || self.runtime.ride.bulk().status() == Status::Scanning
        {
            self.tick();
        }
    }

    /// The device as a power-off leaves it: a new runtime over the same
    /// journal and card.
    fn reboot(mut self) -> Self {
        self.runtime = booted(Profile::HeartRate);
        self.transport = Transport::default();
        self.scan();
        attach(&mut self.runtime);
        self
    }

    fn command(&mut self, words: &str) -> &'static str {
        let mut out = String::new();
        let (journal, card) = (&mut self.journal, &mut self.card);
        self.runtime
            .command(words, journal, card, self.now, &mut out)
    }

    /// One pass, which serves the phone as the device's passes do.
    fn tick(&mut self) {
        self.runtime.serve_phone(
            &mut self.transport,
            &mut self.ap,
            &mut self.journal,
            &mut self.card,
            self.now,
        );
        self.runtime.tick(
            &mut self.journal,
            &mut self.card,
            self.now,
            &mut self.sensors,
            &mut Absent,
            Observations {
                position: &Absent,
                network_time: Default::default(),
                input: &Absent,
                physical: no_physical_sensors(),
                fitted: FITTED,
            },
        );
    }

    fn press(&mut self, role: Role) {
        let now = self.now;
        self.runtime
            .input_received(press(role), now, now, &mut self.sensors);
    }

    /// Ride about nine seconds and save the ride, as the rider does.
    fn ride(&mut self) {
        self.runtime.navigation.go(To::Page(Page::Ride));
        self.now += 1_000;
        self.press(Role::Act);
        let start = self.now;
        while self.now < start + 9_000 {
            self.sensors.data(HEART_RATE, HEART_72, self.now);
            self.tick();
            self.now += 250;
        }
        self.press(Role::Act);
        for _ in 0..4 {
            self.now += 50;
            self.tick();
        }
        self.now += 400;
        self.press(Role::Back);
        self.now += 400;
        self.press(Role::Act);
        for _ in 0..20 {
            self.now += 100;
            self.tick();
        }
        assert!(!self.runtime.recorder_busy());
        self.runtime.navigation.go(To::Page(Page::Home));
    }

    fn serve(&mut self) {
        self.now += 20;
        self.runtime.serve_phone(
            &mut self.transport,
            &mut self.ap,
            &mut self.journal,
            &mut self.card,
            self.now,
        );
    }

    /// The whole response: head and body.
    fn request(&mut self, method: Method, path: &str, query: &str) -> (String, Vec<u8>) {
        self.runtime.hold_bond(Some(BOND));
        self.transport.link = PhoneLink::Connected;
        self.transport.ask(method, path, query, "");
        let mut response = Vec::new();
        for _ in 0..4000 {
            self.serve();
            response.append(&mut self.transport.pending);
            if self.transport.finished {
                let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                let body = response.split_off(split);
                return (String::from_utf8(response).unwrap(), body);
            }
        }
        panic!("{path} never finished");
    }

    fn status(&mut self, method: Method, path: &str, query: &str) -> u16 {
        let (head, _) = self.request(method, path, query);
        head[9..12].parse().unwrap()
    }

    /// The ids `/api/activities` lists, newest first, once listing is done.
    fn listed(&mut self) -> Vec<String> {
        for _ in 0..100 {
            let (_, body) = self.request(Method::Get, "/api/activities", "");
            let body = String::from_utf8(body).unwrap();
            if body.contains(r#""indexing":false"#) {
                return body
                    .split(r#""id":""#)
                    .skip(1)
                    .map(|rest| rest[..rest.find('"').unwrap()].to_string())
                    .collect();
            }
        }
        panic!("indexing never ended");
    }

    /// The rides the RIDES page lists, by ride id, newest first.
    fn page_lists(&mut self) -> Vec<u32> {
        self.listed();
        let listed = self.runtime.listed_rides().unwrap();
        listed.map(|(_, ride)| ride.ride_id).collect()
    }

    /// Download `id`'s FIT file, as the phone's sync does.
    fn download(&mut self, id: &str) -> Kept {
        let path = std::format!("/api/activities/{id}.fit");
        let (head, fit) = self.request(Method::Get, &path, START);
        assert!(head.starts_with("HTTP/1.1 200"), "{id}: {head}");
        let receipt = super::phone::header(&head, "X-Receipt").map(|r| r.parse().unwrap());
        let crc = u16::from_le_bytes([fit[fit.len() - 2], fit[fit.len() - 1]]);
        Kept {
            id: id.to_string(),
            receipt,
            crc,
        }
    }

    fn confirm(&mut self, kept: &Kept, receipt: u32, crc: u16) -> u16 {
        let query = std::format!("activity={}&receipt={receipt}&crc={crc}", kept.id);
        self.status(Method::Post, "/api/synced", &query)
    }

    /// The phone's sync: download each listed ride and confirm its receipt.
    fn sync(&mut self) {
        for id in self.listed() {
            let kept = self.download(&id);
            let receipt = kept.receipt.expect("a card ride carries a receipt");
            assert_eq!(self.confirm(&kept, receipt, kept.crc), 204, "{id}");
        }
    }

    fn held(&mut self) -> Vec<u32> {
        on_phone::load(&mut self.card).unwrap().ids.to_vec()
    }
}

fn ride_ids(ids: &[String]) -> Vec<u32> {
    ids.iter()
        .map(|id| id[id.find('-').unwrap() + 1..].parse().unwrap())
        .collect()
}

#[test]
fn five_card_rides_synced_leave_three_and_a_sixth_ride_trims_again() {
    let mut bench = Bench::new(true);
    for _ in 0..5 {
        bench.ride();
    }
    let listed = bench.listed();
    assert_eq!(ride_ids(&listed), [5, 4, 3, 2, 1]);
    assert!(listed.iter().all(|id| id.starts_with('b')), "{listed:?}");
    let records = bench.runtime.ride.bulk().next_slot();

    bench.sync();
    assert_eq!(ride_ids(&bench.listed()), [5, 4, 3]);
    assert_eq!(bench.page_lists(), [5, 4, 3], "the RIDES page agrees");
    assert_eq!(bench.held(), [1, 2, 3, 4, 5]);
    assert_eq!(
        bench.runtime.ride.bulk().next_slot(),
        records,
        "the log keeps every record"
    );
    // The device is never asked for what it no longer lists, and says so.
    let gone = &listed[4];
    let fit = std::format!("/api/activities/{gone}.fit");
    assert_eq!(bench.status(Method::Get, &fit, START), 404);
    let path = std::format!("/api/activities/{gone}");
    assert_eq!(bench.status(Method::Delete, &path, ""), 404);

    // A sixth ride pushes the oldest kept one out once it is on the phone.
    bench.ride();
    assert_eq!(ride_ids(&bench.listed()), [6, 5, 4]);
    bench.sync();
    assert_eq!(ride_ids(&bench.listed()), [6, 5, 4]);
    assert_eq!(bench.held(), [1, 2, 3, 4, 5, 6]);

    let mut bench = bench.reboot();
    assert_eq!(
        ride_ids(&bench.listed()),
        [6, 5, 4],
        "kept across a restart"
    );
    assert_eq!(bench.page_lists(), [6, 5, 4]);
}

#[test]
fn only_the_newest_exports_receipt_and_crc_confirm_a_card_ride() {
    let mut bench = Bench::new(true);
    for _ in 0..4 {
        bench.ride();
    }
    let listed = bench.listed();
    let oldest = listed.last().unwrap().clone();
    let first = bench.download(&oldest);
    let receipt = first.receipt.unwrap();
    assert_eq!(bench.confirm(&first, receipt, first.crc ^ 1), 409);
    assert_eq!(bench.confirm(&first, receipt ^ 1, first.crc), 409);
    let never = Kept {
        id: listed[1].clone(),
        receipt: None,
        crc: first.crc,
    };
    assert_eq!(
        bench.confirm(&never, receipt, first.crc),
        409,
        "a ride never downloaded is downloaded again"
    );
    let second = bench.download(&oldest);
    assert_ne!(second.receipt, first.receipt);
    assert_eq!(bench.confirm(&first, receipt, first.crc), 409, "stale");
    assert_eq!(bench.listed().len(), 4, "nothing confirmed, nothing leaves");
    assert!(bench.held().is_empty());

    assert_eq!(
        bench.confirm(&second, second.receipt.unwrap(), second.crc),
        204
    );
    assert_eq!(ride_ids(&bench.listed()), [4, 3, 2]);
    assert_eq!(
        bench.confirm(&second, second.receipt.unwrap(), second.crc),
        204,
        "a lost reply asked again"
    );
    // An unconfirmed ride stays however old it is.
    bench.ride();
    assert_eq!(ride_ids(&bench.listed()), [5, 4, 3, 2]);
}

#[test]
fn internal_rides_stay_beside_card_rides_that_leave() {
    let mut bench = Bench::new(false);
    for _ in 0..2 {
        bench.ride();
    }
    let internal = bench.listed();
    assert!(
        internal.iter().all(|id| id.starts_with('i')),
        "{internal:?}"
    );
    let kept = bench.download(&internal[0]);
    assert_eq!(kept.receipt, None, "a durable internal ride needs none");
    assert_eq!(bench.confirm(&kept, 1, kept.crc), 404);

    assert_eq!(bench.command("RIDE BULK INIT"), "ACCEPTED");
    while bench.runtime.ride.bulk().status() != vana_domain::ride::log::Status::Ready {
        bench.tick();
    }
    bench.command("RIDE BULK STATUS");
    let internal_records = bench.runtime.ride.internal().next_slot();
    for _ in 0..4 {
        bench.ride();
    }
    for id in bench.listed() {
        let kept = bench.download(&id);
        if let Some(receipt) = kept.receipt {
            assert!(id.starts_with('b'));
            assert_eq!(bench.confirm(&kept, receipt, kept.crc), 204);
        }
    }
    let listed = bench.listed();
    let card: Vec<&String> = listed.iter().filter(|id| id.starts_with('b')).collect();
    assert_eq!(card.len(), on_phone::KEEP, "{listed:?}");
    assert_eq!(
        listed.iter().filter(|id| id.starts_with('i')).count(),
        2,
        "internal rides stay: {listed:?}"
    );
    assert_eq!(bench.runtime.ride.internal().next_slot(), internal_records);
}
