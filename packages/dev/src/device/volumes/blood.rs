use std::io::{ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::{env, fs};

use device_api::bulk;
use firmware_console::transfer::request;
use firmware_services::store;

use super::*;
use crate::transfer::{self, HEADER, REPLY_SECONDS};

struct Blood {
    wire: UnixStream,
    interrupt_at: Option<u64>,
    writes: Vec<u64>,
}

impl Link for &mut Blood {
    fn send(&mut self, data: &[u8], _: Instant) -> Result<()> {
        let frame = request(data[..HEADER].try_into().unwrap()).expect("valid request header");
        if frame.op == Op::TerrainWrite as u16 {
            if self.interrupt_at == Some(frame.arg) {
                return Err("interrupted upload".into());
            }
            self.writes.push(frame.arg);
        }
        self.wire
            .write_all(data)
            .map_err(|e| format!("send to Blood: {e}"))
    }

    fn receive(&mut self, into: &mut Vec<u8>, _: Instant) -> Result<bool> {
        let mut bytes = [0; HEADER + MAX_PAYLOAD];
        match self.wire.read(&mut bytes) {
            Ok(0) => Err("Blood closed the transfer before replying".into()),
            Ok(n) => {
                into.extend_from_slice(&bytes[..n]);
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(format!("read from Blood: {e}")),
        }
    }
}

fn with_sim(store: Option<&[u8]>, exercise: impl FnOnce(Blood, &Path) -> Result<()>) -> Result<()> {
    let sim = env::var_os("BLOOD_SIM").expect("run packages/firmware/blood/check --reference");
    let dir = env::temp_dir().join(format!("blood-volumes-{}", crate::nanos()));
    fs::create_dir(&dir).unwrap();
    let mut command = Command::new(sim);
    command.env_remove("BLOOD_TEST_STORE");
    if let Some(bytes) = store {
        let path = dir.join("store.img");
        fs::write(&path, bytes).unwrap();
        command.env("BLOOD_TEST_STORE", path);
    }
    let (wire, peer) = UnixStream::pair().unwrap();
    wire.set_read_timeout(Some(REPLY_SECONDS)).unwrap();
    wire.set_write_timeout(Some(REPLY_SECONDS)).unwrap();
    let mut child = command
        .arg("--transfer-test")
        .stdin(OwnedFd::from(peer.try_clone().unwrap()))
        .stdout(OwnedFd::from(peer))
        .spawn()
        .unwrap();
    let link = Blood {
        wire,
        interrupt_at: Some(VERIFY_SECTORS as u64),
        writes: vec![],
    };
    let result = exercise(link, &dir);
    fs::remove_dir_all(dir).unwrap();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    result?;
    assert!(status.success(), "Blood exited with {status}");
    Ok(())
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn volume_transfer() -> Result<()> {
    with_sim(None, exercise)
}

fn exercise(mut link: Blood, dir: &Path) -> Result<()> {
    let (root, _) = transfer::with(&mut link, inspect)?;
    assert_eq!(root["layout"], "volumes");
    assert_eq!(
        root["volumes"],
        json!([
            {"name": "RIDES", "start": 2, "sectors": 98},
            {"name": "FILES", "start": 100, "sectors": 98},
            {"name": "TERRAIN", "start": 198, "sectors": 520}
        ])
    );
    assert_eq!(root["files"]["files"], 1);
    assert_eq!(root["terrain"]["state"], "empty");
    assert_eq!(root["store"]["state"], "uninitialized");

    let path = dir.join("pack");
    let mut pack: Vec<_> = (0..(VERIFY_SECTORS + 1) * SECTOR + 1)
        .map(|i| (i % 251) as u8)
        .collect();
    fs::write(&path, &pack).unwrap();
    let digest = digest_file(&path)?;
    let write = TerrainWrite {
        path: &path,
        tag: Some("TEST-PACK"),
        digest: &digest,
        resume: true,
        force: false,
    };
    let cut = transfer::with(&mut link, |s| terrain_write(s, &write));
    assert_eq!(cut.unwrap_err(), "interrupted upload");
    link.interrupt_at = None;
    link.writes.clear();
    let (ready, _) = transfer::with(&mut link, |s| terrain_write(s, &write))?;
    assert_eq!(
        link.writes,
        [VERIFY_SECTORS as u64],
        "only the tail needs writing"
    );
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["generation"], 2);
    let (verified, _) = transfer::with(&mut link, |s| terrain_verify(s, &path, &digest))?;
    assert_eq!(verified, ready);
    assert_eq!(transfer::with(&mut link, inspect)?.0["terrain"], ready);

    *pack.last_mut().unwrap() ^= 1;
    fs::write(&path, &pack).unwrap();
    let error = transfer::with(&mut link, |s| terrain_verify(s, &path, &digest)).unwrap_err();
    assert!(error.contains("differ from the file"), "{error}");

    let name = "course.dat";
    let output = dir.join(name);
    transfer::with(&mut link, |s| {
        let before = files_list(s)?;
        files_put(s, name, b"first")?;
        let replacement = &pack[..MAX_PAYLOAD + 1];
        files_put(s, name, replacement)?;
        files_get(s, name, &output)?;
        assert_eq!(fs::read(&output).unwrap(), replacement);
        files_delete(s, name)?;
        assert_eq!(
            files_get(s, name, &output).unwrap_err(),
            "FilesStat failed: not_found"
        );
        assert_eq!(files_list(s)?, before);
        Ok(())
    })?;
    Ok(())
}

struct StoreImage(Vec<store::Sector>);

impl bulk::ReadWrite for StoreImage {
    fn entropy(&mut self) -> u64 {
        7
    }

    fn owned_info(&mut self) -> std::result::Result<bulk::OwnedInfo, bulk::Error> {
        Ok(bulk::OwnedInfo {
            start_sector: 0,
            sectors: self.0.len() as u64,
            sector_size: bulk::SECTOR_SIZE as u16,
        })
    }

    fn owned_read(
        &mut self,
        sector: u64,
        output: &mut [u8],
    ) -> std::result::Result<(), bulk::Error> {
        let run = bulk::sectors_mut(output)?;
        run.copy_from_slice(&self.0[sector as usize..][..run.len()]);
        Ok(())
    }

    fn owned_write(&mut self, sector: u64, input: &[u8]) -> std::result::Result<(), bulk::Error> {
        let run = bulk::sectors(input)?;
        self.0[sector as usize..][..run.len()].copy_from_slice(run);
        Ok(())
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn store_transfer() -> Result<()> {
    let sectors = store::DATA + 3 * u64::from(store::CHUNK);
    let mut image = StoreImage(vec![[0; SECTOR]; sectors as usize]);
    let mut sector = [0; SECTOR];
    let mut store = store::format(&mut image, 42, &mut sector).unwrap();
    let name = store::Name::new("traces/000001-12345678.trace").unwrap();
    let trace: Vec<_> = (0..19 * store::PAYLOAD + 37)
        .map(|i| (i % 251) as u8)
        .collect();
    let (first, tail) = trace.split_at(17 * store::PAYLOAD);
    let mut file = store.create(&mut image, &name, None, &mut sector).unwrap();
    file.append(&mut store, &mut image, first, &mut sector)
        .unwrap();

    // Reserve the middle chunk. Reopening the trace seals its short first chunk.
    let other = store::Name::new("other").unwrap();
    store.create(&mut image, &other, None, &mut sector).unwrap();
    let mut file = store
        .open_append(&mut image, &name, None, &mut sector)
        .unwrap();
    file.append(&mut store, &mut image, tail, &mut sector)
        .unwrap();
    file.sync(&mut store, &mut image, &mut sector).unwrap();

    with_sim(Some(image.0.as_flattened()), |mut link, dir| {
        let output = dir.join("download.trace");
        transfer::with(&mut link, |session| {
            let listed = store_list(session, TRACES)?;
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0]["name"], name.as_str());
            assert_eq!(listed[0]["chunks"], 2);
            let report = store_get(session, name.as_str(), &output)?;
            assert_eq!(
                report,
                json!({"name": name.as_str(), "records": 20, "bytes": trace.len()})
            );
            assert_eq!(fs::read(output).unwrap(), trace);
            Ok(())
        })?;
        Ok(())
    })
}
