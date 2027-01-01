use super::{kept, Bike, Json, Phone, RideEntry, B64};
use crate::sync::{ride_file, ride_name, Listed};
use base64::Engine;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

mod internal;
mod wifi;

pub(super) struct Peer {
    child: Child,
    out: BufReader<ChildStdout>,
    radio: bool,
    statuses: Vec<u16>,
    listed: Vec<Listed>,
    indexing: bool,
    prefixes: Vec<usize>,
}

impl Peer {
    fn open(command: &mut Command, radio: bool) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            out,
            radio,
            statuses: Vec::new(),
            listed: Vec::new(),
            indexing: false,
            prefixes: Vec::new(),
        }
    }

    fn reply(&mut self) -> Json {
        let mut line = String::new();
        assert_ne!(
            self.out.read_line(&mut line).unwrap(),
            0,
            "C606 transport closed"
        );
        serde_json::from_str(&line).unwrap()
    }

    fn native(&mut self, op: &Json) -> Json {
        writeln!(self.child.stdin.as_mut().unwrap(), "{op}").unwrap();
        self.reply()
    }

    pub(super) fn ack(&mut self, op: &Json) {
        if self.radio {
            assert_eq!(self.native(op)["ok"], true);
        }
    }

    pub(super) fn exchange(&mut self, op: &Json, request: &[u8]) -> Vec<u8> {
        let frames = if self.radio {
            B64.decode(self.native(op)["frames"].as_str().unwrap())
                .unwrap()
        } else {
            self.child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(request)
                .unwrap();
            let mut frames = Vec::new();
            loop {
                let mut prefix = [0; 2];
                self.out.read_exact(&mut prefix).unwrap();
                frames.extend(prefix);
                let len = usize::from(u16::from_le_bytes(prefix));
                if len == 0 {
                    break;
                }
                assert!(len <= 254);
                let start = frames.len();
                frames.resize(start + len, 0);
                self.out.read_exact(&mut frames[start..]).unwrap();
            }
            frames
        };
        let plain = crate::link::response(&frames).unwrap();
        let status = std::str::from_utf8(&plain[9..12]).unwrap();
        self.statuses.push(status.parse().unwrap());
        if request[2..].starts_with(b"GET /api/activities ") {
            let body = crate::device::body(std::str::from_utf8(&plain).unwrap()).unwrap();
            let list: crate::sync::Activities = serde_json::from_str(body).unwrap();
            if self.indexing {
                assert!(
                    list.activities.starts_with(&self.listed),
                    "listing changed during indexing"
                );
            }
            if list.indexing {
                self.prefixes.push(list.activities.len());
            }
            self.indexing = list.indexing;
            self.listed = list.activities;
        }
        frames
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.child.stdin.take();
        let status = self.child.wait();
        if !std::thread::panicking() {
            assert!(status.unwrap().success());
        }
    }
}

fn first_pass(mut peer: Peer) -> Phone {
    let radio = peer.radio;
    let revision = if radio {
        let link = peer.reply();
        let att = link["att_mtu"].as_u64().expect("negotiated ATT MTU");
        let rx = link["rx_mtu"].as_u64().expect("L2CAP receive MTU");
        println!("ATT MTU {att} bytes, L2CAP receive MTU {rx} bytes");
        assert!(att >= 23 && rx >= 23);
        for (name, observed) in [("BLOOD_C606_EXPECT_ATT", att), ("BLOOD_C606_MTU", rx)] {
            if let Ok(expected) = std::env::var(name) {
                assert_eq!(observed, expected.parse::<u64>().unwrap(), "{name}");
            }
        }
        serde_json::from_value(link["revision"].clone()).unwrap()
    } else {
        1
    };
    let bike = Bike {
        blood: Some(peer),
        revision,
        ..Bike::default()
    };
    let mut phone = Phone::new(bike, true);
    if radio {
        phone.clock = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as f64;
    }
    let view = phone.near().pass();
    assert!(view.connected && !view.failed, "{}", view.line);
    for _ in 0..32 {
        if !phone.bike.blood.as_ref().unwrap().indexing {
            break;
        }
        assert!(phone.bike.acked.is_none(), "partial list acknowledged");
        let view = phone.remind().pass();
        assert!(view.connected && !view.failed, "{}", view.line);
    }
    assert!(
        !phone.bike.blood.as_ref().unwrap().indexing,
        "activity index did not finish"
    );
    assert_eq!(phone.bike.acked, Some(revision));
    phone
}

fn sync(peer: Peer, expected: Option<&[u8]>, card: bool) {
    let mut phone = first_pass(peer);
    let manifest = phone.manifest();
    assert_eq!(manifest.rides.len(), 1);
    let name = manifest.rides.keys().next().unwrap();
    let fit = &phone.files[&format!("app:/data/ride-{name}.fit")];
    assert_eq!(fit.get(8..12), Some(b".FIT".as_slice()));
    if let Some(usb) = expected {
        assert!(
            fit == usb,
            "the BLE download differs from the USB reference"
        );
    } else if card {
        assert_eq!(name, "ride3-1700000000");
    } else {
        assert_eq!(name, "ride1-1700000000");
    }
    assert_eq!(kept(&manifest, name), (None, false));
    assert_eq!(phone.uploads(), [format!("domain:one:{name}")]);
    phone.pass();
    assert_eq!(phone.channels(), 1);
    assert_eq!(phone.uploads().len(), 1);
    let statuses = &phone.bike.blood.as_ref().unwrap().statuses;
    if card {
        assert_eq!(statuses, &[204, 200, 200], "eMMC rides need no RAM receipt");
    } else {
        assert_eq!(
            statuses,
            &[204, 200, 200, 204],
            "clock, activity list, FIT, receipt"
        );
    }
}

fn sync_recent(peer: Peer) -> Phone {
    let mut phone = first_pass(peer);
    let manifest = phone.manifest();
    assert_eq!(manifest.rides.len(), 4);
    let dated = ["ride4-1700000100", "ride3-1700000000"];
    for name in dated {
        assert_eq!(kept(&manifest, name), (None, false));
        let fit = &phone.files[&format!("app:/data/ride-{name}.fit")];
        assert_eq!(fit.get(8..12), Some(b".FIT".as_slice()));
    }
    for name in ["ride2-b3-2", "ride1-b0-1"] {
        assert_eq!(
            manifest.rides[name],
            RideEntry::Refused {
                why: "no_clock".into()
            }
        );
        assert!(!phone
            .files
            .contains_key(&format!("app:/data/ride-{name}.fit")));
    }
    let uploads = dated.map(|name| format!("domain:one:{name}"));
    assert_eq!(phone.uploads(), uploads);
    phone.pass();
    assert_eq!(phone.channels(), 1);
    assert_eq!(phone.uploads(), uploads);
    let peer = phone.bike.blood.as_ref().unwrap();
    assert!(peer
        .listed
        .iter()
        .map(|ride| ride.id.as_str())
        .eq(["b11-4", "b7-3", "b3-2", "b0-1"]));
    assert_eq!(peer.statuses, [204, 200, 200, 200, 422, 422]);
    phone
}

fn recent(export: &Path, library: bool) -> Vec<Json> {
    let read = |file: &str| -> Json {
        serde_json::from_slice(&std::fs::read(export.join(file)).unwrap()).unwrap()
    };
    let mut usb = read("fit.json");
    let rides = usb["rides"].as_array_mut().unwrap();
    if library {
        let manifest = read("manifest.json");
        let ids = |ride: &Json| ride["ride_id"].as_u64().unwrap();
        assert!(
            manifest["rides"]
                .as_array()
                .unwrap()
                .iter()
                .map(ids)
                .eq(rides.iter().map(ids)),
            "USB manifest and FIT index disagree"
        );
    }
    rides.split_off(rides.len().saturating_sub(32))
}

fn sync_export(command: &mut Command, radio: bool, card: &Path, internal: Option<&Path>) {
    let mut bulk = recent(card, internal.is_some());
    let mut flash = internal.map(|path| recent(path, true)).unwrap_or_default();
    let count = bulk.len() + flash.len();
    let mut phone = first_pass(Peer::open(command, radio));
    let manifest = phone.manifest();
    assert_eq!(manifest.rides.len(), count);
    let peer = phone.bike.blood.as_ref().unwrap();
    assert_eq!(peer.listed.len(), count);
    let mut statuses = vec![204, 200];
    let mut uploads = Vec::new();
    let mut bytes = 0;
    for item in &peer.listed {
        // Each journal contributes its newest 32 in reverse recording order.
        let (prefix, export, expected) = if item.id.starts_with('i') {
            (
                'i',
                internal.unwrap(),
                flash.pop().expect("unexpected internal ride"),
            )
        } else {
            ('b', card, bulk.pop().expect("unexpected card ride"))
        };
        let id = expected["ride_id"].as_u64().unwrap();
        let slot = expected["start_slot"].as_u64().unwrap();
        assert_eq!(item.id, format!("{prefix}{slot}-{id}"));
        assert_eq!(u64::from(item.ride), id);
        let name = ride_name(item);
        let dated = expected["dated"].as_bool();
        if dated == Some(true) {
            assert!(item.start.is_some());
            assert_eq!(kept(&manifest, &name), (None, false));
            let fit = std::fs::read(export.join(format!("ride-{id}.fit"))).unwrap();
            assert!(
                phone.files[&ride_file(&name)] == fit,
                "FIT differs for {}",
                item.id
            );
            statuses.push(200);
            bytes += fit.len();
            uploads.push(format!("domain:one:{name}"));
        } else {
            let why = match expected["fit_error"].as_str() {
                Some("no samples") => "empty",
                Some(error) if error.starts_with("start time outside FIT dates") => "bad_clock",
                Some(error) if error.starts_with("no UTC in ride") => "no_clock",
                None if dated == Some(false) => "no_clock",
                other => panic!("unexpected FIT result for ride {id}: {other:?}"),
            };
            if why != "bad_clock" {
                assert!(item.start.is_none());
            }
            assert_eq!(
                manifest.rides[&name],
                RideEntry::Refused { why: why.into() }
            );
            assert!(!phone.files.contains_key(&ride_file(&name)));
            statuses.push(422);
        }
    }
    assert_eq!(phone.uploads(), uploads);
    // Each partial prefix triggers another list request after its FITs.
    for &prefix in peer.prefixes.iter().rev() {
        statuses.insert(2 + prefix, 200);
    }
    let passes = peer.prefixes.len() as u32 + 1;
    phone.pass();
    assert_eq!(phone.channels(), passes);
    assert_eq!(phone.uploads(), uploads);
    assert_eq!(phone.bike.blood.as_ref().unwrap().statuses, statuses);
    println!("activity list passes {passes}");
    println!("{count} recent rides checked against USB, {bytes} FIT bytes");
}

#[test]
#[ignore = "packages/firmware/blood/check --export=DIR uses a private USB export"]
fn sync_exported_card() {
    let internal = std::env::var_os("BLOOD_C606_INTERNAL").map(PathBuf::from);
    let path = std::env::var_os("BLOOD_EXPORT").expect("BLOOD_EXPORT");
    let export = Path::new(&path);
    let mut command = Command::new(std::env::var_os("BLOOD_SIM").expect("BLOOD_SIM"));
    let trace = if internal.is_some() {
        export.join("rider.trace")
    } else {
        PathBuf::from("/dev/null")
    };
    command
        .arg(trace)
        .arg("--load")
        .arg(export.join("ride-slots.bin"))
        .args(["--activity", "recent", "--phone"]);
    if let Some(dir) = &internal {
        command.arg("--internal").arg(dir.join("internal.bin"));
    }
    sync_export(&mut command, false, export, internal.as_deref());
}

#[test]
#[ignore = "packages/firmware/blood/check --companion builds the native simulator"]
fn sync_a_blood_ride() {
    let sim = std::env::var_os("BLOOD_SIM").expect("BLOOD_SIM");
    let mut command = Command::new(&sim);
    command.args(["../../firmware/blood/scenarios/ride.trace", "--phone"]);
    sync(Peer::open(&mut command, false), None, false);
    let mut command = Command::new(&sim);
    command.args([
        "../../firmware/blood/scenarios/card.trace",
        "--card",
        "@demo",
        "--phone",
    ]);
    sync(Peer::open(&mut command, false), None, true);
    let mut command = Command::new(&sim);
    command.args([
        "../../firmware/blood/scenarios/recent.trace",
        "--card",
        "@demo",
        "--activity",
        "recent",
        "--phone",
    ]);
    let card = sync_recent(Peer::open(&mut command, false));
    wifi::exercise(Path::new(&sim));
    internal::exercise(Path::new(&sim), command, &card);
}

#[test]
#[ignore = "packages/firmware/blood/check --c606=FILE pairs with a bench device"]
fn sync_c606() {
    let path = std::env::var_os("BLOOD_C606_FIT").expect("expected an explicit USB reference FIT");
    let mut command = Command::new("cargo");
    command
        .current_dir("../../..")
        .args(["dev", "ble-http", "--usb-pair", "--companion"]);
    let card = std::env::var_os("BLOOD_C606_CARD").is_some_and(|s| s == "true");
    let internal = std::env::var_os("BLOOD_C606_INTERNAL").map(PathBuf::from);
    let activity = std::env::var_os("BLOOD_C606_ACTIVITY").filter(|s| !s.is_empty());
    if internal.is_some() {
        command.arg("--library");
    } else if card {
        command.arg("--card");
        if let Some(id) = &activity {
            command.arg(id);
        }
    }
    if let Some(mtu) = std::env::var_os("BLOOD_C606_MTU") {
        command.arg("--mtu").arg(mtu);
    }
    if internal.is_some() || (card && activity.is_some_and(|s| s == "recent")) {
        sync_export(&mut command, true, Path::new(&path), internal.as_deref());
    } else {
        let fit = std::fs::read(path).unwrap();
        assert_eq!(fit.get(8..12), Some(b".FIT".as_slice()));
        sync(Peer::open(&mut command, true), Some(&fit), card);
    }
}
