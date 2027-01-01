use super::{kept, Bike, Json, Phone, B64};
use base64::Engine;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) struct Peer {
    child: Child,
    out: BufReader<ChildStdout>,
    radio: bool,
    statuses: Vec<u16>,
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

fn sync(mut peer: Peer, expected: Option<&[u8]>, card: bool) {
    let revision = if peer.radio {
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
    if expected.is_some() {
        phone.clock = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as f64;
    }
    let view = phone.near().pass();
    assert!(view.connected && !view.failed, "{}", view.line);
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
    assert_eq!(phone.bike.acked, Some(revision));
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
}

#[test]
#[ignore = "packages/firmware/blood/check --c606=FILE pairs with a bench device"]
fn sync_c606() {
    let path = std::env::var_os("BLOOD_C606_FIT").expect("expected an explicit USB reference FIT");
    let fit = std::fs::read(path).unwrap();
    assert_eq!(fit.get(8..12), Some(b".FIT".as_slice()));
    let mut command = Command::new("cargo");
    command
        .current_dir("../../..")
        .args(["dev", "ble-http", "--usb-pair", "--companion"]);
    let card = std::env::var_os("BLOOD_C606_CARD").is_some_and(|s| s == "true");
    if card {
        command.arg("--card");
        if let Some(id) = std::env::var_os("BLOOD_C606_ACTIVITY").filter(|s| !s.is_empty()) {
            command.arg(id);
        }
    }
    if let Some(mtu) = std::env::var_os("BLOOD_C606_MTU") {
        command.arg("--mtu").arg(mtu);
    }
    sync(Peer::open(&mut command, true), Some(&fit), card);
}
