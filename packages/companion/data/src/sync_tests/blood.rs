use super::{kept, Bike, Phone};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};

pub(super) struct Simulator {
    child: Child,
    statuses: Vec<u16>,
}

impl Simulator {
    pub(super) fn exchange(&mut self, request: &[u8]) -> Vec<u8> {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(request)
            .unwrap();
        let out = self.child.stdout.as_mut().unwrap();
        let mut frames = Vec::new();
        loop {
            let mut prefix = [0; 2];
            out.read_exact(&mut prefix).unwrap();
            frames.extend(prefix);
            let len = usize::from(u16::from_le_bytes(prefix));
            if len == 0 {
                break;
            }
            assert!(len <= 254);
            let start = frames.len();
            frames.resize(start + len, 0);
            out.read_exact(&mut frames[start..]).unwrap();
        }
        let plain = crate::link::response(&frames).unwrap();
        let status = std::str::from_utf8(&plain[9..12]).unwrap();
        self.statuses.push(status.parse().unwrap());
        frames
    }
}

#[test]
#[ignore = "packages/firmware/blood/check --companion builds the native simulator"]
fn sync_a_blood_ride() {
    let child = Command::new(std::env::var_os("BLOOD_SIM").expect("BLOOD_SIM"))
        .args(["../../firmware/blood/scenarios/ride.trace", "--phone"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let bike = Bike {
        simulator: Some(Simulator {
            child,
            statuses: Vec::new(),
        }),
        ..Bike::default()
    };
    let mut phone = Phone::new(bike, true);
    let view = phone.near().pass();
    assert!(view.connected && !view.failed, "{}", view.line);
    let fit = &phone.files["app:/data/ride-ride1-1700000000.fit"];
    assert_eq!(fit.get(8..12), Some(b".FIT".as_slice()));
    assert_eq!(kept(&phone.manifest(), "ride1-1700000000"), (None, false));
    assert_eq!(phone.uploads(), ["domain:one:ride1-1700000000"]);
    assert_eq!(phone.bike.acked, Some(phone.bike.revision));
    phone.pass();
    assert_eq!(phone.channels(), 1);
    assert_eq!(phone.uploads().len(), 1);
    let Simulator {
        mut child,
        statuses,
    } = phone.bike.simulator.take().unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(
        statuses,
        [204, 200, 200, 204],
        "clock, activity list, FIT, receipt"
    );
}
