use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

use device_api::bulk::{self, Error, OwnedInfo, ReadWrite, SECTOR_SIZE};
use firmware_console::commands::volumes as device_volumes;
use firmware_console::transfer as device;

use super::*;
use crate::volumes;

const SECTORS: u64 = 7_733_248;

#[derive(Default)]
struct Card {
    written: BTreeMap<u64, [u8; SECTOR_SIZE]>,
}

impl ReadWrite for Card {
    fn entropy(&mut self) -> u64 {
        7
    }
    fn owned_info(&mut self) -> std::result::Result<OwnedInfo, Error> {
        Ok(OwnedInfo {
            start_sector: 0,
            sectors: SECTORS,
            sector_size: 512,
        })
    }
    fn owned_read(&mut self, sector: u64, output: &mut [u8]) -> std::result::Result<(), Error> {
        let run = bulk::sectors_mut(output)?;
        if sector + run.len() as u64 > SECTORS {
            return Err(Error::Range);
        }
        for (sector, output) in (sector..).zip(run) {
            *output = self
                .written
                .get(&sector)
                .copied()
                .unwrap_or([0xff; SECTOR_SIZE]);
        }
        Ok(())
    }
    fn owned_write(&mut self, sector: u64, input: &[u8]) -> std::result::Result<(), Error> {
        let run = bulk::sectors(input)?;
        if sector + run.len() as u64 > SECTORS {
            return Err(Error::Range);
        }
        for (sector, input) in (sector..).zip(run) {
            self.written.insert(sector, *input);
        }
        Ok(())
    }
}

/// The device end: decodes each request, serves it, and queues the reply
/// one byte at a time behind some line noise, as a tty may deliver it.
struct Device {
    session: device::Session,
    card: Card,
    replies: VecDeque<u8>,
    terrain_writes: usize,
    /// The link drops at this many terrain writes, as a pulled cable does.
    cut_at: Option<usize>,
}

impl Device {
    fn new() -> Device {
        let mut card = Card::default();
        let mut said = String::new();
        assert_eq!(
            device_volumes::execute(device_volumes::Command::Init, &mut card, &mut said),
            "OK",
            "{said}"
        );
        Device {
            session: device::Session::default(),
            card,
            replies: VecDeque::new(),
            terrain_writes: 0,
            cut_at: None,
        }
    }
}

impl Link for &mut Device {
    fn send(&mut self, data: &[u8], _deadline: Instant) -> crate::Result<()> {
        let header: &[u8; HEADER] = data[..HEADER].try_into().unwrap();
        let request = device::request(header).expect("a valid request header");
        if request.op == device::op::TERRAIN_WRITE {
            if self.cut_at == Some(self.terrain_writes) {
                return Err("the link dropped".into());
            }
            self.terrain_writes += 1;
        }
        let payload = &data[HEADER..];
        let mut out = [0u8; MAX_PAYLOAD];
        let reply = self
            .session
            .handle(&request, payload, &mut self.card, &mut out);
        self.replies.extend(b"C6V\x00noise");
        self.replies
            .extend(device::encode_reply(&request, &reply, &out[..reply.length]));
        self.replies.extend(&out[..reply.length]);
        Ok(())
    }

    fn receive(&mut self, into: &mut Vec<u8>, _deadline: Instant) -> crate::Result<bool> {
        match self.replies.pop_front() {
            Some(byte) => {
                into.push(byte);
                Ok(true)
            }
            None => Err("the device sent nothing more".into()),
        }
    }
}

#[test]
fn a_file_put_reads_back_and_lists() {
    let mut device = Device::new();
    let data: Vec<u8> = (0..9000u32).map(|i| (i * 7) as u8).collect();
    let mut said = String::new();
    assert_eq!(
        device_volumes::execute(
            device_volumes::Command::FilesFormat,
            &mut device.card,
            &mut said
        ),
        "OK",
        "{said}"
    );
    let ((put, listed, got), _) = with(&mut device, |session| {
        let put = volumes::files_put(session, "workouts/today.vw", &data)?;
        let listed = volumes::files_list(session)?;
        let out = std::env::temp_dir().join(format!("device-files-{}", crate::nanos()));
        let got = volumes::files_get(session, "workouts/today.vw", &out)?;
        assert_eq!(std::fs::read(&out).unwrap(), data);
        std::fs::remove_file(out).unwrap();
        Ok((put, listed, got))
    })
    .unwrap();
    assert_eq!(put["length"], 9000);
    assert_eq!(put["crc32"], format!("{:08x}", crc32fast::hash(&data)));
    assert_eq!(listed[0]["name"], "workouts/today.vw");
    assert_eq!(got["crc32"], put["crc32"]);
    assert!(device.session.ended());
}

#[test]
fn inspect_reads_the_volume_table_and_every_store() {
    let mut device = Device::new();
    let (inspected, _) = with(&mut device, volumes::inspect).unwrap();
    assert_eq!(inspected["layout"], "volumes");
    assert_eq!(inspected["sectors"], SECTORS);
    assert_eq!(inspected["terrain"]["state"], "empty");
    let names: Vec<&str> = inspected["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|volume| volume["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"TERRAIN"), "{names:?}");
}

#[test]
fn a_terrain_pack_writes_verifies_and_is_then_already_installed() {
    let mut device = Device::new();
    let pack: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
    let path = std::env::temp_dir().join(format!("device-pack-{}", crate::nanos()));
    std::fs::write(&path, &pack).unwrap();
    let digest = volumes::digest_file(&path).unwrap();
    let mut write = volumes::TerrainWrite {
        path: &path,
        tag: None,
        digest: &digest,
        resume: true,
        force: false,
    };
    let refused = with(&mut device, |session| {
        volumes::terrain_write(session, &write)
    });
    assert!(
        refused.unwrap_err().contains("--tag"),
        "a new pack needs its tag"
    );
    write.tag = Some("TEST-PACK");
    device.session = device::Session::default();
    let (written, _) = with(&mut device, |session| {
        volumes::terrain_write(session, &write)
    })
    .unwrap();
    assert_eq!(written["state"], "ready");
    assert_eq!(written["length"], 70_000);
    let writes = device.terrain_writes;
    write.tag = None;
    device.session = device::Session::default();
    let (again, _) = with(&mut device, |session| {
        volumes::terrain_write(session, &write)
    })
    .unwrap();
    assert_eq!(
        again["tag"], "TEST-PACK",
        "the installed pack keeps its tag"
    );
    assert_eq!(
        device.terrain_writes, writes,
        "the same pack is only verified"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn the_ride_log_reads_in_batches_with_invalid_containers_as_zero_slots() {
    use firmware_services::{sector_log, volume};
    let mut device = Device::new();
    let mut sector = [0u8; SECTOR_SIZE];
    let mut vol = volume::open(&mut device.card, &volume::RIDES, &mut sector).unwrap();
    let mut log =
        sector_log::format(&mut vol, b"VANA-RIDES-V1\0\0\0", 7, &[], &mut sector).unwrap();
    for index in 0..40u8 {
        log.append(&mut vol, &[index; 256], &mut sector).unwrap();
    }
    log.append(&mut vol, &[0xEE; 100], &mut sector).unwrap();
    let (store, start) = (log.store_id(), vol.extent().start);
    device
        .card
        .written
        .insert(start + sector_log::DATA_START + 17, [0; SECTOR_SIZE]);
    let mut slots = Vec::new();
    with(&mut device, |session| {
        crate::rides::read_log(session, store, 41, |index, slot| {
            slots.push((index, slot.map(<[u8]>::to_vec)));
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(slots.len(), 41);
    for (index, slot) in slots {
        match index {
            17 | 40 => assert_eq!(slot, None, "record {index}"),
            _ => assert_eq!(slot, Some(vec![index as u8; 256]), "record {index}"),
        }
    }
    assert_eq!(crate::rides::RIDES_NONE, device::RIDES_NONE);
}

#[test]
fn a_missing_store_file_fails_and_leaves_no_output() {
    let mut device = Device::new();
    let out = std::env::temp_dir().join(format!("device-store-{}", crate::nanos()));
    let failed = with(&mut device, |session| {
        assert_eq!(
            volumes::store_list(session, "traces/")?,
            Vec::<serde_json::Value>::new()
        );
        volumes::store_get(session, "traces/000001-00000000.trace", &out)
    });
    assert!(failed.is_err());
    assert!(!out.exists());
    assert!(
        device.session.ended(),
        "the session ends even when its work fails"
    );
}

#[test]
fn trace_names_order_by_their_sequence() {
    assert_eq!(volumes::sequence("traces/000042-1a2b3c4d.trace"), "000042");
    assert_eq!(volumes::sequence("000007-ffffffff.trace"), "000007");
}

#[test]
fn an_interrupted_terrain_write_resumes_after_what_verified() {
    let mut device = Device::new();
    let pack: Vec<u8> = (0..300_000u32).map(|i| (i % 249) as u8).collect();
    let path = std::env::temp_dir().join(format!("device-resume-{}", crate::nanos()));
    std::fs::write(&path, &pack).unwrap();
    let digest = volumes::digest_file(&path).unwrap();
    let write = volumes::TerrainWrite {
        path: &path,
        tag: Some("TEST-PACK"),
        digest: &digest,
        resume: true,
        force: false,
    };
    device.cut_at = Some(40);
    assert!(
        with(&mut device, |session| volumes::terrain_write(
            session, &write
        ))
        .is_err()
    );
    device.cut_at = None;
    device.terrain_writes = 0;
    device.session = device::Session::default();
    device.replies.clear();
    let verified = with(&mut device, |session| {
        volumes::terrain_verify(session, &path, &digest)
    });
    assert!(
        verified.unwrap_err().contains("writing"),
        "verify refuses a pack still being written"
    );
    assert_eq!(device.terrain_writes, 0, "verify writes nothing");
    device.session = device::Session::default();
    device.replies.clear();
    let (status, _) = with(&mut device, volumes::inspect).unwrap();
    assert_eq!(
        status["terrain"]["state"], "writing",
        "verify resumes nothing"
    );
    let all = pack.len().div_ceil(4096);
    device.cut_at = None;
    device.terrain_writes = 0;
    device.session = device::Session::default();
    device.replies.clear();
    let (resumed, _) = with(&mut device, |session| {
        volumes::terrain_write(session, &write)
    })
    .unwrap();
    assert_eq!(resumed["state"], "ready");
    assert!(
        device.terrain_writes < all - 30,
        "{} of {all} writes again: the verified part is not rewritten",
        device.terrain_writes
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn the_host_pages_store_lists_as_the_device_does() {
    assert_eq!(volumes::STORE_PAGE, device::STORE_PAGE);
}

#[test]
fn a_store_that_is_not_ready_fails_its_listing() {
    let mut device = Device::new();
    let (inspected, _) = with(&mut device, volumes::inspect).unwrap();
    assert_ne!(inspected["store"]["status"], "ok", "{inspected}");
    device.session = device::Session::default();
    device.replies.clear();
    assert!(
        with(&mut device, |session| volumes::store_list(
            session,
            volumes::TRACES
        ))
        .is_err()
    );
}
