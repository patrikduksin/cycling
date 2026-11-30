use super::*;
use crate::testing::{Media, Rng};
use crate::trace::Event;
use crate::trace::origin::Found;
use crate::trace::recorder::{Record, Recorder};
use crate::trace::spool::{Spool, Spooled};
use crate::trace::{Header, encode_header};
use crate::volume::{Extent, Table};
use device_api::bulk::SECTOR_SIZE;
use device_api::server::PhoneLink;
use std::string::String;
use std::vec;
use std::vec::Vec;

const REGION: u64 = 5_777_407;
/// What the C606's exchange queues ahead of the phone.
const ROOM: usize = 4096;

fn table(media: &mut Media, sector: &mut Sector) -> Table {
    match volume::read(media, sector).unwrap() {
        Layout::Table(table) => table,
        _ => unreachable!(),
    }
}

fn store_of(media: &mut Media, sector: &mut Sector) -> Extent {
    table(media, sector).find(&volume::STORE).unwrap()
}

fn card() -> (Media, Sector) {
    let mut media = Media::new(REGION);
    let mut sector = [0u8; SECTOR_SIZE];
    let table = volume::create(&mut media, &mut sector).unwrap();
    let extent = table.find(&volume::STORE).unwrap();
    store::format(&mut Volume::new(&mut media, extent), 2, &mut sector).unwrap();
    (media, sector)
}

/// A closed trace of `bytes` random bytes, synced now and then so its
/// records are of many lengths; the bytes.
fn closed(media: &mut Media, sector: &mut Sector, name: &str, bytes: usize, seed: u64) -> Vec<u8> {
    let extent = store_of(media, sector);
    let mut volume = Volume::new(media, extent);
    let mut store = store::mount(&mut volume, sector).unwrap();
    let name = Name::new(name).unwrap();
    let traces = Some(Dir::new(TRACES).unwrap());
    let mut appender = store.create(&mut volume, &name, traces, sector).unwrap();
    let mut rng = Rng::new(seed);
    let mut written = Vec::new();
    while written.len() < bytes {
        let n = (rng.range(1, 900) as usize).min(bytes - written.len());
        let piece: Vec<u8> = (0..n).map(|_| rng.byte()).collect();
        appender
            .append(&mut store, &mut volume, &piece, sector)
            .unwrap();
        if rng.one_in(3) {
            appender.sync(&mut store, &mut volume, sector).unwrap();
        }
        written.extend_from_slice(&piece);
    }
    appender.sync(&mut store, &mut volume, sector).unwrap();
    written
}

/// What `cargo dev store get` assembles of `name`.
fn pulled(media: &mut Media, sector: &mut Sector, name: &str) -> Vec<u8> {
    let extent = store_of(media, sector);
    let mut volume = Volume::new(media, extent);
    let store = store::mount(&mut volume, sector).unwrap();
    let name = Name::new(name).unwrap();
    let mut reader = store.reader(&mut volume, &name, sector).unwrap();
    let (mut bytes, mut out) = (Vec::new(), [0u8; PAYLOAD]);
    loop {
        match reader.next(&store, &mut volume, &mut out, sector).unwrap() {
            Next::Record(n) => bytes.extend_from_slice(&out[..n]),
            Next::Hole { .. } => {}
            Next::End => return bytes,
        }
    }
}

/// Card reads that size `name` from its start: its records, and the ones
/// tried after its last.
fn sizing_reads(media: &mut Media, sector: &mut Sector, name: &str) -> u64 {
    let extent = store_of(media, sector);
    let mut volume = Volume::new(media, extent);
    let store = store::mount(&mut volume, sector).unwrap();
    let mut reader = store
        .reader(&mut volume, &Name::new(name).unwrap(), sector)
        .unwrap();
    let mut out = [0u8; PAYLOAD];
    let mut records = 0;
    while let Next::Record(_) = reader.next(&store, &mut volume, &mut out, sector).unwrap() {
        records += 1;
    }
    let chunk = u64::from(store.chunk_sectors());
    records + (chunk - records % chunk) % chunk
}

/// The phone's end of the exchange: one request at a time, and room for
/// [`ROOM`] bytes a pass.
#[derive(Default)]
struct Phone {
    request: Option<Request>,
    response: Vec<u8>,
    finished: bool,
    room: usize,
    next_id: u32,
}

impl Phone {
    fn ask(&mut self, target: &str) {
        self.next_id += 1;
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut request = Request::new(Method::Get);
        request.id = self.next_id;
        request.path.push_str(path).unwrap();
        request.query.push_str(query).unwrap();
        self.request = Some(request);
        self.response.clear();
        self.finished = false;
    }

    fn handed(&self) -> Option<u32> {
        self.request
            .as_ref()
            .filter(|_| !self.finished)
            .map(|request| request.id)
    }
}

impl Server for Phone {
    fn listen(&mut self, _: device_api::server::Listen) {}
    fn request(&self) -> Option<Request> {
        self.request.clone().filter(|_| !self.finished)
    }
    fn read(&mut self, _: u32, _: &mut [u8]) -> usize {
        0
    }
    fn room(&self) -> usize {
        self.room
    }
    fn write(&mut self, id: u32, bytes: &[u8]) -> usize {
        if self.finished || self.handed() != Some(id) {
            return 0;
        }
        let n = bytes.len().min(self.room);
        self.room -= n;
        self.response.extend_from_slice(&bytes[..n]);
        n
    }
    fn finish(&mut self, id: u32) {
        if self.handed() == Some(id) {
            self.finished = true;
        }
    }
    fn link(&mut self) -> PhoneLink {
        PhoneLink::Connected
    }
    fn announce(&mut self, _: u32, _: bool) {}
    fn bond(&mut self) -> Option<device_api::server::Bond> {
        None
    }
    fn answer_traces(&mut self, _: u32) -> bool {
        true
    }
}

#[derive(Debug)]
struct Response {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Response {
    fn parse(bytes: &[u8]) -> Self {
        let end = bytes
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("a whole head");
        let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        Self {
            status,
            head,
            body: bytes[end + 4..].to_vec(),
        }
    }

    fn header(&self, name: &str) -> Option<u64> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            (key == name).then(|| value.parse().unwrap())
        })
    }

    /// `(name, size, open)` of each listed trace, in order.
    fn listed(&self) -> Vec<(String, Option<u64>, bool)> {
        let text = String::from_utf8(self.body.clone()).unwrap();
        let text: String = text.chars().filter(|c| *c != ' ').collect();
        let inner = text
            .strip_prefix(r#"{"traces":["#)
            .and_then(|rest| rest.strip_suffix("]}"))
            .unwrap_or_else(|| panic!("not a list: {text}"));
        inner
            .split("},{")
            .filter(|entry| !entry.is_empty())
            .map(|entry| {
                let entry = entry.trim_matches(['{', '}']);
                let field = |key: &str| {
                    let at = entry.find(&std::format!("\"{key}\":"))? + key.len() + 3;
                    Some(entry[at..].split(',').next().unwrap().trim_matches('"'))
                };
                (
                    String::from(field("name").unwrap()),
                    field("size").map(|size| size.parse().unwrap()),
                    field("open").unwrap() == "true",
                )
            })
            .collect()
    }
}

/// A card, the downloads and a phone, passes 10 ms apart. Every pass is
/// held to the reads a pass may make.
struct Device {
    media: Media,
    sector: Sector,
    downloads: Downloads,
    phone: Phone,
    now: u64,
    step_ms: u64,
    card: Card,
    /// Card reads a pass may make: [`READS`], and one listing or opening
    /// of a file, which reads the directory and the chunk table.
    bound: u64,
    /// The most card reads one pass made.
    most: u64,
}

impl Device {
    fn new() -> Self {
        let (mut media, mut sector) = card();
        let extent = store_of(&mut media, &mut sector);
        let store = store::mount(&mut Volume::new(&mut media, extent), &mut sector).unwrap();
        let table = u64::from(store.chunks()).div_ceil((SECTOR_SIZE / 4) as u64);
        Self {
            media,
            sector,
            downloads: Downloads::new(),
            phone: Phone::default(),
            now: 0,
            step_ms: 10,
            card: Card::Idle,
            bound: (READS + store::DIR_SECTORS) as u64 + table,
            most: 0,
        }
    }

    fn pass(&mut self, recording: Recording<'_>) {
        self.now += self.step_ms;
        self.phone.room = ROOM;
        let handed = self.phone.handed();
        let reads = self.media.reads;
        self.downloads.serve(
            &mut self.phone,
            handed,
            &mut self.media,
            recording,
            self.card,
            self.now,
            &mut self.sector,
        );
        let read = self.media.reads - reads;
        self.most = self.most.max(read);
        assert!(read <= self.bound, "a pass read {read} sectors");
    }

    /// Passes until the phone's request is answered; how many.
    #[track_caller]
    fn answer(&mut self, recording: Recording<'_>) -> (Response, u64) {
        for passes in 1..100_000 {
            self.pass(recording);
            if self.phone.finished {
                return (Response::parse(&self.phone.response), passes);
            }
        }
        panic!("no answer");
    }

    /// The response to `target`, asked again after each `Retry-After`, as
    /// the phone does.
    #[track_caller]
    fn get_with(&mut self, target: &str, recording: Recording<'_>) -> Response {
        loop {
            self.phone.ask(target);
            let (response, _) = self.answer(recording);
            let Some(retry) = response.header("Retry-After") else {
                return response;
            };
            self.phone.request = None;
            for _ in 0..retry * 1_000 / self.step_ms {
                self.pass(recording);
            }
        }
    }

    #[track_caller]
    fn get(&mut self, target: &str) -> Response {
        self.get_with(target, Recording::Off)
    }

    /// Passes between requests until a list gives every size; how many.
    fn sized(&mut self) -> u64 {
        let mut passes = 0;
        loop {
            let list = self.get("/api/traces");
            if list.listed().iter().all(|(_, size, _)| size.is_some()) {
                return passes;
            }
            self.phone.request = None;
            for _ in 0..100 {
                self.pass(Recording::Off);
            }
            passes += 100;
        }
    }
}

#[test]
fn the_list_answers_at_once_and_gives_each_size_a_pull_assembles_once_learned() {
    let mut device = Device::new();
    let (media, sector) = (&mut device.media, &mut device.sector);
    let first = closed(media, sector, "traces/000001-0000000a.trace", 3_000, 1);
    let second = closed(media, sector, "traces/000002-0000000b.trace", 1_300_000, 2);
    let third = closed(media, sector, "traces/000003-0000000c.trace", 486, 3);
    assert_eq!(
        pulled(media, sector, "traces/000002-0000000b.trace"),
        second
    );
    device.phone.ask("/api/traces");
    let (list, passes) = device.answer(Recording::Off);
    assert_eq!((list.status, passes), (200, 1), "{}", list.head);
    assert_eq!(list.header("Content-Length"), Some(list.body.len() as u64));
    let names: Vec<_> = list.listed().into_iter().map(|(name, ..)| name).collect();
    assert_eq!(
        names,
        [
            "000003-0000000c.trace",
            "000002-0000000b.trace",
            "000001-0000000a.trace"
        ]
    );
    device.phone.request = None;
    device.sized();
    assert_eq!(
        device.get("/api/traces").listed(),
        [
            (
                "000003-0000000c.trace".into(),
                Some(third.len() as u64),
                false
            ),
            (
                "000002-0000000b.trace".into(),
                Some(second.len() as u64),
                false
            ),
            (
                "000001-0000000a.trace".into(),
                Some(first.len() as u64),
                false
            ),
        ]
    );
}

#[test]
fn many_traces_list_in_one_pass_and_size_between_requests_within_a_passs_reads() {
    let mut device = Device::new();
    let (mut sizes, mut reads) = (Vec::new(), 0);
    // Small ones end early in their chunk: reading to their end tries
    // every record after the last, hundreds of reads.
    for (k, bytes) in [200, 486, 3_000, 40_000, 260_000, 1_300_000]
        .iter()
        .cycle()
        .take(14)
        .enumerate()
    {
        let name = std::format!("traces/{:06}-0000000a.trace", k + 1);
        let (media, sector) = (&mut device.media, &mut device.sector);
        sizes.push(closed(media, sector, &name, *bytes, k as u64).len() as u64);
        reads += sizing_reads(media, sector, &name);
    }
    sizes.reverse();
    device.phone.ask("/api/traces");
    let (list, passes) = device.answer(Recording::Off);
    assert_eq!(passes, 1, "the list waits on no size");
    let listed = list.listed();
    assert_eq!(listed.len(), 14);
    assert!(listed.iter().all(|(_, size, _)| size.is_none()));
    device.phone.request = None;
    let passes = device.sized();
    let listed = device.get("/api/traces").listed();
    let got: Vec<_> = listed.iter().map(|(_, size, _)| size.unwrap()).collect();
    assert_eq!(got, sizes);
    std::println!(
        "{reads} reads sized them in {passes} passes, at most {} reads a pass",
        device.most
    );
    // A pass mounts the store (4 reads) and spends the rest on records;
    // each file costs a pass or two to open, and `sized` counts by 100.
    assert!(
        passes <= reads / (READS as u64 - 4) + 400,
        "sizing reads on between passes: {passes} passes"
    );
}

#[test]
fn pieces_of_a_file_from_any_offset_join_up_to_what_a_pull_assembles() {
    let mut device = Device::new();
    let name = "traces/000002-0000000b.trace";
    let bytes = closed(&mut device.media, &mut device.sector, name, 1_300_000, 2);
    let size = bytes.len() as u64;
    let mut joined = Vec::new();
    while (joined.len() as u64) < size {
        let piece = device.get(&std::format!(
            "/api/traces/000002-0000000b.trace?offset={}&length=262144",
            joined.len()
        ));
        assert_eq!(piece.status, 200, "{}", piece.head);
        assert_eq!(piece.header("X-Trace-Size"), Some(size));
        assert_eq!(
            piece.header("Content-Length"),
            Some(piece.body.len() as u64)
        );
        assert!(piece.body.len() <= 262_144);
        joined.extend_from_slice(&piece.body);
    }
    assert!(joined == bytes, "the pieces join up to the file");
    let mut rng = Rng::new(7);
    for _ in 0..20 {
        let offset = rng.below(size);
        let length = rng.range(1, 5_000);
        let piece = device.get(&std::format!(
            "/api/traces/000002-0000000b.trace?offset={offset}&length={length}"
        ));
        let end = (offset + length).min(size) as usize;
        assert!(piece.body == bytes[offset as usize..end], "offset {offset}");
    }
    let rest = device.get("/api/traces/000002-0000000b.trace?offset=1299000");
    assert!(rest.body == bytes[1_299_000..], "no length: to the end");
    let end = device.get(&std::format!(
        "/api/traces/000002-0000000b.trace?offset={size}"
    ));
    assert_eq!((end.status, end.body.len()), (200, 0));
}

#[test]
fn an_unknown_name_is_404_and_an_offset_past_the_end_416() {
    let mut device = Device::new();
    let name = "traces/000001-0000000a.trace";
    let bytes = closed(&mut device.media, &mut device.sector, name, 2_000, 1);
    for missing in [
        "/api/traces/000009-0000000a.trace",
        "/api/traces/..",
        "/api/traces/a/b",
        "/api/traces/",
    ] {
        assert_eq!(device.get(missing).status, 404, "{missing}");
    }
    let past = device.get(&std::format!(
        "/api/traces/000001-0000000a.trace?offset={}",
        bytes.len() + 1
    ));
    assert_eq!(past.status, 416);
    assert_eq!(past.header("X-Trace-Size"), Some(bytes.len() as u64));
    let garbled = device.get("/api/traces/000001-0000000a.trace?offset=ten");
    assert_eq!(garbled.status, 400);
}

#[test]
fn a_file_not_yet_sized_asks_for_a_retry_and_each_retry_reads_on() {
    let mut device = Device::new();
    let name = "traces/000001-0000000a.trace";
    let bytes = closed(&mut device.media, &mut device.sector, name, 1_300_000, 4);
    let reads = sizing_reads(&mut device.media, &mut device.sector, name);
    device.step_ms = 100;
    let target = "/api/traces/000001-0000000a.trace?offset=5";
    let (mut retries, mut passes) = (0, 0);
    loop {
        device.phone.ask(target);
        let (answer, waited) = device.answer(Recording::Off);
        passes += waited;
        if answer.status == 200 {
            assert!(answer.body == bytes[5..]);
            break;
        }
        assert_eq!(answer.status, 503, "{}", answer.head);
        assert!(answer.head.contains("Retry-After: 2"));
        assert!(answer.body.ends_with(br#""indexing"}"#));
        assert!(waited * device.step_ms <= SIZING_MS + device.step_ms);
        retries += 1;
        assert!(retries < 30, "the retries make no headway");
        device.phone.request = None;
        for _ in 0..20 {
            device.pass(Recording::Off);
        }
        passes += 20;
    }
    assert!(retries > 0, "a request waits at most SIZING_MS");
    // Sizing it once, then reading it again to send it.
    assert!(
        passes <= 2 * reads / (READS as u64 - 4) + 100,
        "each retry reads on: {passes} passes"
    );
}

#[test]
fn a_busy_card_gets_a_retry_at_once_and_a_body_under_way_ends_short() {
    let mut device = Device::new();
    let name = "traces/000001-0000000a.trace";
    let bytes = closed(&mut device.media, &mut device.sector, name, 300_000, 4);
    for (card, recording) in [
        (Card::Riding, Recording::Off),
        (Card::Closed, Recording::Off),
        (Card::Closing, Recording::Off),
        (Card::Idle, Recording::Settling),
    ] {
        device.card = card;
        for target in ["/api/traces", "/api/traces/000001-0000000a.trace"] {
            device.phone.ask(target);
            let (answer, passes) = device.answer(recording);
            assert_eq!((answer.status, passes), (503, 1), "{card:?} {target}");
            assert_eq!(answer.header("Retry-After"), Some(2));
            assert!(answer.body.ends_with(br#""busy"}"#));
        }
    }
    device.card = Card::Idle;
    assert_eq!(device.get("/api/traces/000001-0000000a.trace").body, bytes);
    // A slow phone: the card closes while the body goes out.
    device.phone.ask("/api/traces/000001-0000000a.trace");
    for _ in 0..3 {
        device.pass(Recording::Off);
    }
    assert!(!device.phone.finished);
    device.card = Card::Closed;
    device.pass(Recording::Off);
    assert!(device.phone.finished, "the response ends");
    let short = Response::parse(&device.phone.response);
    assert!((short.body.len() as u64) < short.header("Content-Length").unwrap());
}

#[test]
fn a_file_that_reads_back_shorter_than_its_size_ends_at_what_reads_back() {
    let mut device = Device::new();
    let name = "traces/000001-0000000a.trace";
    closed(&mut device.media, &mut device.sector, name, 300_000, 4);
    let target = "/api/traces/000001-0000000a.trace";
    let size = device.get(target).header("X-Trace-Size").unwrap();
    // Its last record no longer reads back.
    let last = *device.media.written.keys().max().unwrap();
    device.media.written.remove(&last);
    let left = pulled(&mut device.media, &mut device.sector, name);
    assert!((left.len() as u64) < size);
    let short = device.get(target);
    assert_eq!(short.header("X-Trace-Size"), Some(size));
    assert!((short.body.len() as u64) < size, "it ends short");
    let again = device.get(target);
    assert_eq!(again.header("X-Trace-Size"), Some(left.len() as u64));
    assert!(again.body == left);

    // This session's file, whose drain counts bytes that do not read back.
    let name = Name::new(name).unwrap();
    let durable = left.len() as u64 + 1_000;
    let open = Recording::Open(&name, durable);
    let short = device.get_with(target, open);
    assert_eq!(short.header("X-Trace-Size"), Some(durable));
    assert!(short.body.len() <= left.len());
    let again = device.get_with(target, open);
    assert_eq!(again.header("X-Trace-Size"), Some(left.len() as u64));
    assert!(again.body == left);
    let list = device.get_with("/api/traces", Recording::Open(&name, durable + 50));
    assert_eq!(
        list.listed(),
        [(
            "000001-0000000a.trace".into(),
            Some(left.len() as u64 + 50),
            true
        )]
    );
}

#[test]
fn this_sessions_trace_reads_consistently_while_its_drain_appends() {
    let mut device = Device::new();
    let mut file = File::stage(&mut device.media, &mut device.sector);
    let mut recorder: Spooled<Vec<u8>, Vec<u8>> =
        Recorder::new(vec![0u8; 4096], Spool::new(vec![0u8; 64 * 1024]));
    let header = || {
        let header = Header {
            build: [0; 20],
            device: "c606",
            boot: 7,
            terrain: Found::Absent,
        };
        let mut bytes = vec![0u8; 4096];
        let len = encode_header(&header, &mut bytes).unwrap();
        bytes.truncate(len);
        Some((bytes, 7))
    };
    let mut rng = Rng::new(9);
    let mut have: Vec<u8> = Vec::new();
    let mut sizes = Vec::new();
    let mut asked = false;
    for pass in 0..3_000u64 {
        let now = pass * 10;
        recorder.record(&Event::Pass { now_ms: now });
        for _ in 0..rng.range(0, 6) {
            let text: String = (0..rng.range(1, 200))
                .map(|_| char::from(b'a' + rng.below(26) as u8))
                .collect();
            recorder.record(&Event::Command(&text));
        }
        file.pass(
            &mut recorder,
            &mut device.media,
            Card::Idle,
            header,
            now,
            &mut device.sector,
        )
        .unwrap();
        if !asked {
            let target = std::format!(
                "/api/traces/000001-00000007.trace?offset={}&length=20000",
                have.len()
            );
            device.phone.ask(&target);
            asked = true;
        }
        device.pass(Recording::of(&file));
        if device.phone.finished {
            let piece = Response::parse(&device.phone.response);
            asked = false;
            if piece.status == 503 && piece.body.ends_with(br#""busy"}"#) {
                // The file has not opened yet.
                assert!(have.is_empty());
                continue;
            }
            assert_eq!(piece.status, 200, "{}", piece.head);
            let size = piece.header("X-Trace-Size").unwrap();
            let sent = piece.body.len() as u64;
            assert_eq!(piece.header("Content-Length"), Some(sent), "a whole body");
            assert!(have.len() as u64 + sent <= size);
            if sent > 0 {
                sizes.push(size);
            }
            have.extend_from_slice(&piece.body);
        }
    }
    file.sync(&mut recorder, &mut device.media, 30_000, &mut device.sector)
        .unwrap();
    device.phone.ask("/api/traces");
    while !device.phone.finished {
        device.pass(Recording::of(&file));
    }
    let open = Response::parse(&device.phone.response).listed();
    let durable = match &file {
        File::Open(_, _, drain) => drain.durable(),
        _ => unreachable!(),
    };
    assert_eq!(
        open,
        [("000001-00000007.trace".into(), Some(durable), true)]
    );
    let name = "traces/000001-00000007.trace";
    let whole = pulled(&mut device.media, &mut device.sector, name);
    assert!(
        whole.len() > 2 * PAYLOAD * 512,
        "the file spans chunks it linked"
    );
    assert!(sizes.windows(2).all(|w| w[0] <= w[1]), "it only grows");
    assert!(have.len() > whole.len() / 2, "the phone kept up");
    assert!(
        whole.starts_with(&have),
        "what was sent is the file's start"
    );
    let list = device.get("/api/traces");
    assert_eq!(list.listed()[0].0, "000001-00000007.trace");
    assert!(!list.listed()[0].2, "a closed file once its session is off");
}
