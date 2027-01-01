use super::{Json, Peer};
use crate::shapes::Wifi;
use crate::wifi::{self, Flight, Next, Write};
use crate::{device, http_request, link};
use std::path::{Path, PathBuf};
use std::process::Command;

const PASSWORD: &str = "correct horse";
const WRONG: &str = "wrong horse";

struct Settings(PathBuf);

impl Drop for Settings {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn request(peer: &mut Peer, method: &str, path: &str, body: &str) -> String {
    let frames = link::request(&http_request(method, path, body.as_bytes()));
    let reply = peer.exchange(&Json::Null, &frames);
    let raw = String::from_utf8(link::response(&reply).unwrap()).unwrap();
    assert!(
        !raw.contains(PASSWORD) && !raw.contains(WRONG),
        "Wi-Fi password echoed"
    );
    raw
}

fn status(peer: &mut Peer) -> Wifi {
    let raw = request(peer, "GET", "/api/wifi", "");
    wifi::wifi(device::body(&raw).unwrap()).unwrap()
}

fn run(peer: &mut Peer, write: Write) -> Next {
    let mut flight = Flight::new(write);
    let mut next = Next::Retry;
    loop {
        let w = &flight.write;
        let raw = match next {
            Next::Retry => request(peer, w.method(), w.path(), &w.body()),
            Next::Poll => request(peer, "GET", "/api/wifi", ""),
            _ => return next,
        };
        next = flight.advance(&raw);
    }
}

fn join(peer: &mut Peer, ssid: &str, password: &str, error: Option<&str>, outcome: &str) {
    let next = run(
        peer,
        Write::Join {
            ssid: ssid.into(),
            password: password.into(),
        },
    );
    let Next::Settled { error: actual, .. } = &next else {
        panic!("join did not settle: {next:?}");
    };
    assert_eq!(actual.as_deref(), error);
    assert_eq!(wifi::joined(ssid, next).outcome, outcome);
}

pub(super) fn exercise(sim: &Path) {
    let path = std::env::temp_dir().join(format!("blood-wifi-{}.bin", std::process::id()));
    std::fs::File::create_new(&path).unwrap();
    let settings = Settings(path);
    let boot = |restore: bool| {
        let mut command = Command::new(sim);
        command
            .args(["--phone", "--card", "@training", "--save-settings"])
            .arg(&settings.0);
        if restore {
            command.arg("--settings").arg(&settings.0);
        }
        Peer::open(&mut command, false)
    };

    let mut peer = boot(false);
    assert!(!status(&mut peer).configured);
    assert!(matches!(
        run(&mut peer, Write::Scan),
        Next::Settled { error: None, .. }
    ));
    let raw = request(&mut peer, "GET", "/api/wifi", "");
    let body = device::body(&raw).unwrap();
    let station: Json = device::json(body).unwrap();
    assert_eq!(station["networks"][0]["rssi"], -50);
    assert_eq!(station["networks"][1]["rssi"], -80);
    let scan = wifi::wifi(body).unwrap();
    let networks: Vec<_> = scan
        .networks
        .iter()
        .map(|n| (n.ssid.as_str(), n.bars, n.secure))
        .collect();
    assert_eq!(networks, [("Workshop", 3.0, true), ("Cafe", 1.0, true)]);

    join(
        &mut peer,
        "Workshop",
        WRONG,
        Some("wrong_password"),
        "wrong_password",
    );
    join(
        &mut peer,
        "Absent",
        PASSWORD,
        Some("network_not_found"),
        "failed",
    );
    join(&mut peer, "Workshop", PASSWORD, None, "joined");
    let connected = status(&mut peer);
    assert_eq!(connected.state, "connected");
    assert_eq!(connected.ssid, "Workshop");
    assert_eq!(connected.bars, 3.0);
    drop(peer);

    let mut peer = boot(true);
    assert_eq!(status(&mut peer).ssid, "Workshop");
    assert!(matches!(
        run(&mut peer, Write::Forget),
        Next::Settled { error: None, .. }
    ));
    assert!(!status(&mut peer).configured);
    drop(peer);

    assert!(!status(&mut boot(true)).configured);
}
