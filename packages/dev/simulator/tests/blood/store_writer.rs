use crate::{TRACE, blood_sim};
use device_api::bulk::SECTOR_SIZE;
use firmware_console::transfer::{self, HEADER, MAX_PAYLOAD, Request, op, status};
use firmware_services::checksum::crc32;
use firmware_services::le::{put_u16, put_u32, put_u64};
use firmware_services::store::{self, Name};
use firmware_services::testing::{Media, Tear};
use firmware_services::{sealed, trace, volume};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use std::{env, fs};
use vana_domain::ride::bulk;

const STORE_START: u64 = volume::TABLE + 96;
// In a small STORE, the provisional header, directory and one table sector
// precede the final sealed format header.
const FORMAT_SEAL: u64 = store::DIR_SECTORS as u64 + 2;

struct Card {
    media: Media,
    files: BTreeMap<u32, (Name, Vec<u8>)>,
}

impl Card {
    fn new(chunks: u32, chunk_sectors: u32) -> Self {
        let size = if chunks == 0 {
            0
        } else {
            store::DATA + u64::from(chunks * chunk_sectors)
        };
        let mut media = Media::new(STORE_START + size);
        let mut table = [0; SECTOR_SIZE];
        table[..16].copy_from_slice(volume::MAGIC);
        table[volume::VERSION_AT] = volume::VERSION;
        put_u16(&mut table, 18, if size == 0 { 1 } else { 2 });
        put_u32(&mut table, 20, SECTOR_SIZE as u32);
        put_u64(&mut table, 24, 1);
        put_u64(&mut table, 32, media.sectors);
        table[64..72].copy_from_slice(&volume::RIDES);
        put_u64(&mut table, 80, volume::TABLE);
        put_u64(&mut table, 88, STORE_START - volume::TABLE);
        if size > 0 {
            table[96..104].copy_from_slice(&volume::STORE);
            put_u64(&mut table, 112, STORE_START);
            put_u64(&mut table, 120, size);
        }
        sealed::seal(&mut table);
        media.set(0, table);
        media.set(1, table);
        let mut sector = [0; SECTOR_SIZE];
        let mut rides = volume::open(&mut media, &volume::RIDES, &mut sector).unwrap();
        bulk::start(&mut rides, 0x1001, &mut sector).unwrap();

        if size > 0 && chunk_sectors == store::CHUNK {
            let mut vol = volume::open(&mut media, &volume::STORE, &mut sector).unwrap();
            store::format(&mut vol, 0x2002, &mut sector).unwrap();
        } else if size > 0 {
            // Format the same number of chunks on sparse media. Only the chunk
            // length differs for small images that force fragmentation.
            let mut store = Media::new(store::DATA + u64::from(chunks * store::CHUNK));
            store::format(&mut store, 0x2002, &mut sector).unwrap();
            let header = store.written.get_mut(&0).unwrap();
            put_u32(header, 52, chunk_sectors);
            sealed::seal(header);
            for (index, bytes) in store.written {
                media.set(STORE_START + index, bytes);
            }
        }
        Self {
            media,
            files: BTreeMap::new(),
        }
    }

    fn image(&self, start: u64) -> Vec<u8> {
        (start..self.media.sectors)
            .flat_map(|i| self.media.get(i))
            .collect()
    }

    fn mount(&mut self) -> (store::Store, volume::Volume<'_, Media>, store::Sector) {
        let mut sector = [0; SECTOR_SIZE];
        let mut vol = volume::open(&mut self.media, &volume::STORE, &mut sector).unwrap();
        let mounted = store::mount(&mut vol, &mut sector).unwrap();
        (mounted, vol, sector)
    }

    fn write(&mut self, id: u32, name: &str, data: Vec<u8>) {
        let name = Name::new(name).unwrap();
        let (mut store, mut vol, mut sector) = self.mount();
        let mut file = store.create(&mut vol, &name, None, &mut sector).unwrap();
        file.append(&mut store, &mut vol, &data, &mut sector)
            .unwrap();
        file.sync(&mut store, &mut vol, &mut sector).unwrap();
        self.files.insert(id, (name, data));
    }

    fn delete(&mut self, id: u32) {
        let (name, _) = self.files.remove(&id).unwrap();
        let (mut store, mut vol, mut sector) = self.mount();
        store.delete(&mut vol, &name, &mut sector).unwrap();
    }

    fn ride(&mut self, dir: &Path, rotate: bool) -> Result<Vec<u8>, String> {
        let before = dir.join("before.img");
        let after = dir.join("after.img");
        let capture = dir.join("capture.trace");
        fs::write(&before, self.image(0)).unwrap();
        let mut command = Command::new(blood_sim());
        command
            .args([TRACE, "--ride", "--card"])
            .arg(before)
            .arg("--save-card")
            .arg(&after)
            .arg("--write-trace")
            .arg(&capture)
            .arg("--store-trace");
        if rotate {
            command.arg("--rotate-traces");
        }
        let output = command.output().unwrap();
        if !output.status.success() {
            if after.exists() {
                let saved = fs::read(after).unwrap();
                assert_eq!(
                    &saved[STORE_START as usize * SECTOR_SIZE..],
                    self.image(STORE_START)
                );
            }
            return Err(String::from_utf8(output.stderr).unwrap().trim().to_owned());
        }
        let stdout = String::from_utf8(output.stdout).unwrap();
        let last: serde_json::Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
        assert_eq!(last["medium"], "emmc");
        let image = fs::read(after).unwrap();
        assert_eq!(image.len(), self.media.sectors as usize * SECTOR_SIZE);
        for (i, sector) in image.as_chunks::<SECTOR_SIZE>().0.iter().enumerate() {
            self.media.set(i as u64, *sector);
        }
        Ok(fs::read(capture).unwrap())
    }

    fn round_trip(&mut self, id: u32, sequence: u32, victim: Option<u32>) {
        let before = self.mount().0;
        let dir = env::temp_dir().join(format!(
            "blood-store-{}-{id}-{}",
            std::process::id(),
            before.generation()
        ));
        fs::create_dir(&dir).unwrap();
        if let Some(oldest) = victim {
            assert_eq!(
                self.ride(&dir, false).unwrap_err(),
                "STORE trace: Error.Range"
            );
            self.files.remove(&oldest).unwrap();
        }
        let bytes = self
            .ride(&dir, victim.is_some())
            .expect("Blood STORE trace");
        let after = self.mount().0;
        assert_eq!(after.store_id(), before.store_id());
        assert_eq!(after.generation(), before.generation() + 2);
        let (header, _) = trace::decode(&bytes).unwrap();
        let name = Name::new(&format!("traces/{sequence:06}-{:08x}.trace", header.boot)).unwrap();
        self.files.insert(id, (name, bytes));
        self.check_files(&dir);

        if self.files.len() == store::CAPACITY {
            self.delete(id - 1);
        }
        let data = (0..5 * store::PAYLOAD + 13)
            .map(|i| (i % 251) as u8)
            .collect();
        self.write(id + 1, "rust/after.bin", data);
        self.check_files(&dir);
        fs::remove_dir_all(dir).unwrap();
    }

    fn check_files(&mut self, dir: &Path) {
        let (store, mut vol, mut sector) = self.mount();
        let mut entries = BTreeMap::new();
        store
            .list(&mut vol, &store::Dir::ROOT, &mut sector, |entry| {
                assert!(entries.insert(entry.id, entry.name).is_none());
            })
            .unwrap();
        assert_eq!(entries.len(), self.files.len());
        for (&id, (name, _)) in &self.files {
            assert_eq!(entries.get(&id), Some(name));
        }

        let path = dir.join("store.img");
        fs::write(&path, self.image(STORE_START)).unwrap();
        let (mut wire, peer) = UnixStream::pair().unwrap();
        wire.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut child = Command::new(blood_sim())
            .arg("--transfer-test")
            .env("BLOOD_TEST_STORE", path)
            .stdin(OwnedFd::from(peer.try_clone().unwrap()))
            .stdout(OwnedFd::from(peer))
            .spawn()
            .unwrap();

        // Let Rust serve the same requests. Compare complete frames without
        // implementing a second decoder for the directory or record stream.
        let mut session = transfer::Session::default();
        let mut id = 0;
        let mut call = |op, arg, count, payload: &[u8]| {
            id += 1;
            let request = Request {
                op,
                id,
                arg,
                count,
                length: payload.len() as u32,
                payload_crc: crc32(payload),
            };
            wire.write_all(&transfer::encode_request(&request)).unwrap();
            wire.write_all(payload).unwrap();
            let mut out = [0; MAX_PAYLOAD];
            let reply = session.handle(&request, payload, &mut self.media, &mut out);
            assert_eq!(reply.status, status::OK);
            // Blood omits Rust's timing counters on END.
            let expected = if op == op::END {
                &[][..]
            } else {
                &out[..reply.length]
            };
            let mut header = [0; HEADER];
            wire.read_exact(&mut header).unwrap();
            assert_eq!(header, transfer::encode_reply(&request, &reply, expected));
            let mut data = vec![0; expected.len()];
            wire.read_exact(&mut data).unwrap();
            assert_eq!(data, expected);
            (reply, data)
        };
        for offset in (0..entries.len()).step_by(transfer::STORE_PAGE) {
            call(op::STORE_LIST, offset as u64, 0, b"");
        }
        for (name, expected) in self.files.values() {
            let mut data = Vec::new();
            let mut record = 0;
            loop {
                let (reply, bytes) = call(op::STORE_READ, record, 8, name.as_str().as_bytes());
                if reply.count == 0 {
                    break;
                }
                data.extend(bytes);
                assert!(reply.arg > record);
                record = reply.arg;
            }
            assert_eq!(&data, expected, "{}", name.as_str());
        }
        call(op::END, 0, 0, b"");
        drop(wire);
        assert!(child.wait().unwrap().success());
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn blood_store_trace_on_first_rust_format_with_stale_second_copy() {
    let mut card = Card::new(3, store::CHUNK);
    let unused = STORE_START + store::COPY_B;
    assert_eq!(card.media.get(unused), Media::stale(unused));
    card.round_trip(1, 1, None);
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn blood_store_trace_after_rust_reformat_on_either_copy() {
    for files in 1..=2 {
        let mut card = Card::new(3, store::CHUNK);
        for id in 1..=files {
            card.write(id, &format!("old/{id}"), vec![7; 53]);
        }
        let old = card.mount().0;
        if files == 2 {
            card.media.cut = Some((FORMAT_SEAL, Tear::New));
        }
        let (_, mut vol, mut sector) = card.mount();
        let result = store::format(&mut vol, 0x3003, &mut sector);
        assert_eq!(result.is_err(), files == 2);
        card.media.reboot();
        let new = card.mount().0;
        assert_ne!(new.store_id(), old.store_id());
        assert_eq!(new.generation(), old.generation() + 1);
        card.files.clear();
        card.round_trip(1, 1, None);
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn blood_store_trace_refuses_an_unfinished_rust_reformat() {
    let dir = env::temp_dir().join(format!("blood-store-cut-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for tear in [Tear::Old, Tear::Prefix(2), Tear::Prefix(12)] {
        let mut card = Card::new(3, store::CHUNK);
        card.media.cut = Some((FORMAT_SEAL, tear));
        let (old, mut vol, mut sector) = card.mount();
        assert!(store::format(&mut vol, 0x3003, &mut sector).is_err());
        card.media.reboot();
        assert_eq!(card.mount().0, old);
        assert_eq!(
            card.ride(&dir, false).unwrap_err(),
            "STORE trace: Error.Corrupt"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn blood_store_trace_round_trips_bidirectionally_with_rust() {
    let mut card = Card::new(5, store::CHUNK);
    card.write(1, "kept/notes.bin", vec![11; 2 * store::PAYLOAD + 37]);
    card.write(
        2,
        "traces/000004-deadbeef.trace",
        vec![22; store::PAYLOAD + 19],
    );
    card.round_trip(3, 5, None);
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn blood_store_trace_spans_multiple_noncontiguous_chunks() {
    let mut card = Card::new(96, 2);
    for id in 1..=96 {
        card.write(id, &format!("kept/{id:03}"), vec![id as u8; 64]);
    }
    for id in (1..=96).step_by(2) {
        card.delete(id);
    }
    card.round_trip(97, 1, None);
    for id in [97, 98] {
        let (name, data) = &card.files[&id];
        assert!(data.len() > 2 * store::PAYLOAD);
        let name = *name;
        let (store, mut vol, mut sector) = card.mount();
        let mut starts = Vec::new();
        store
            .chunk_starts(&mut vol, &name, &mut sector, |s| starts.push(s))
            .unwrap();
        assert!(starts.len() >= 2);
        assert!(starts.windows(2).all(|pair| pair[1] > pair[0] + 2));
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn blood_store_trace_refuses_missing_and_full_store_until_rotate_is_requested() {
    let dir = env::temp_dir().join(format!("blood-no-store-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    assert_eq!(
        Card::new(0, 0).ride(&dir, false).unwrap_err(),
        "STORE trace: Error.Foreign"
    );
    fs::remove_dir_all(dir).unwrap();

    let mut card = Card::new(160, 2);
    card.write(
        1,
        "traces/000001-ffffffff.trace.old",
        b"non-canonical".to_vec(),
    );
    card.write(2, "traces/000002-11111111.trace", b"oldest".to_vec());
    card.write(3, "traces/000009-22222222.trace", b"newer".to_vec());
    for id in 4..=store::CAPACITY as u32 {
        card.write(id, &format!("kept/{id:03}"), vec![id as u8; 64]);
    }
    card.round_trip(store::CAPACITY as u32 + 1, 10, Some(2));
}
