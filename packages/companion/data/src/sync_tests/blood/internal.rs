use super::{first_pass, kept, ride_file, Peer, Phone, RideEntry};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Recording(PathBuf);

impl Drop for Recording {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn exercise(sim: &Path, recent: Command, card: &Phone) {
    let dir = std::env::temp_dir().join(format!("blood-nor-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let recording = Recording(dir);
    let image = recording.0.join("internal.bin");
    let fit = recording.0.join("latest.fit");
    let mut recorder = Command::new(sim)
        .args(["-", "--ride", "--internal", "@blank", "--save-internal"])
        .arg(&image)
        .arg("--fit")
        .arg(&fit)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    recorder
        .stdin
        .take()
        .unwrap()
        .write_all(
            b"0 ACT\n0 WHEEL 8540\n2500 ACT\n2600 MOVE\n2700 ACT\n3000 BOOT\n\
              4000 UTC 1700000050000\n4000 ACT\n4000 WHEEL 7100\n7500 ACT\n7600 MOVE\n7700 ACT\n",
        )
        .unwrap();
    assert!(recorder.wait().unwrap().success());
    let expected = fs::read(fit).unwrap();

    let mut alone = Command::new(sim);
    alone.args(["--phone", "--activity", "recent"]);
    for (mut command, reference) in [(recent, Some(card)), (alone, None)] {
        command.arg("--internal").arg(&image);
        let mut phone = first_pass(Peer::open(&mut command, false));
        let manifest = phone.manifest();
        let peer = phone.bike.blood.as_ref().unwrap();
        let mut ids: Vec<_> = peer.listed.iter().map(|r| r.id.as_str()).collect();
        ids.sort_unstable();
        let name = "ride2-1700000050";
        assert_eq!(kept(&manifest, name), (None, false));
        assert!(
            phone.files[&ride_file(name)] == expected,
            "wrong internal FIT"
        );
        assert_eq!(
            manifest.rides["ride1-i0-1"],
            RideEntry::Refused {
                why: "no_clock".into()
            }
        );
        assert!(!phone.files.contains_key(&ride_file("ride1-i0-1")));
        let mut expected_uploads = vec![format!("domain:one:{name}")];
        if let Some(card) = reference {
            expected_uploads.extend(card.uploads());
            assert_eq!(ids, ["b0-1", "b11-4", "b3-2", "b7-3", "i0-1", "i4-2"]);
            assert_eq!(manifest.rides.len(), 6);
            for (key, entry) in card.manifest().rides {
                assert_eq!(&manifest.rides[&key], &entry);
                let path = ride_file(&key);
                assert!(
                    phone.files.get(&path) == card.files.get(&path),
                    "wrong FIT for {key}"
                );
            }
        } else {
            assert_eq!(ids, ["i0-1", "i4-2"]);
            assert_eq!(manifest.rides.len(), 2);
        }
        assert_eq!(
            peer.statuses.len(),
            2 + ids.len(),
            "durable rides need no receipt"
        );
        let mut uploads = phone.uploads();
        uploads.sort();
        expected_uploads.sort();
        assert_eq!(uploads, expected_uploads);
        phone.pass();
        assert_eq!(phone.channels(), 1);
        assert_eq!(phone.uploads().len(), uploads.len());
    }
}
