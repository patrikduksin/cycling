use std::io::{ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::{env, fs};

use firmware_console::transfer::request;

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

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn volume_transfer() -> Result<()> {
    let sim = env::var_os("BLOOD_SIM").expect("run packages/firmware/blood/check --reference");
    let (wire, peer) = UnixStream::pair().unwrap();
    wire.set_read_timeout(Some(REPLY_SECONDS)).unwrap();
    wire.set_write_timeout(Some(REPLY_SECONDS)).unwrap();
    let mut child = Command::new(sim)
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
    let dir = env::temp_dir().join(format!("blood-volumes-{}", crate::nanos()));
    fs::create_dir(&dir).unwrap();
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
