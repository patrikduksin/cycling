use crate::blood_sim;
use device_api::server::Method;
use serde_json::{Value, json};
use shell_simulator::{bulk, sim::Sim};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::{env, fs};

fn request(wire: &mut Vec<u8>, method: Method, path: &str, body: &[u8], chunk: usize) {
    let method = match method {
        Method::Get => "GET",
        Method::Put => "PUT",
        Method::Post => "POST",
        Method::Delete => "DELETE",
        _ => unreachable!(),
    };
    let http = format!(
        "{method} {path} HTTP/1.1\r\nHost: vana\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut bytes = http.into_bytes();
    bytes.extend(body);
    for part in bytes.chunks(chunk) {
        wire.extend((part.len() as u16).to_le_bytes());
        wire.extend(part);
    }
}

fn reply(wire: &mut &[u8]) -> (u16, Value) {
    let mut http = Vec::new();
    loop {
        let mut prefix = [0; 2];
        wire.read_exact(&mut prefix).unwrap();
        let size = u16::from_le_bytes(prefix) as usize;
        if size == 0 {
            break;
        }
        assert!(size <= 254);
        http.extend_from_slice(wire.split_off(..size).unwrap());
    }
    let text = std::str::from_utf8(&http).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, json(body))
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn gpx_over_phone() {
    let track = "<gpx><trk><name>River bend</name><trkseg><trkpt lat='-33.45' lon='-70.66'/>
        <trkpt lat='-33.451' lon='-70.66'/><trkpt lat='-33.451' lon='-70.662'/></trkseg></trk></gpx>";
    let wrap = "<rte><rtept lat='-60' lon='179.999'/><rtept lat='-60' lon='-179.999'/></rte>";
    let spur = "<trk><trkpt lat='0' lon='0'/><trkpt lat='.0027' lon='0'/>
        <trkpt lat='.00324' lon='0'/><trkpt lat='.0027' lon='0'/>
        <trkpt lat='.0027' lon='-.0027'/></trk>";
    let mut long = String::from("<trk>");
    for i in 0..3000 {
        write!(long, "<trkpt lat='1.{i:04}' lon='2'/>").unwrap();
    }
    long.push_str("</trk>");
    // Two corners 20 m apart lose their directions if we scan the thinned VCRS.
    let mut corners = String::from("<trk>");
    for (x, y) in (0..40)
        .map(|i| (0, i * 450))
        .chain((0..4).map(|i| (i * 450, 18000)))
        .chain((0..2050).map(|i| (1800, 18000 + i * 450)))
    {
        write!(corners, "<trkpt lat='0.{y:07}' lon='0.{x:07}'/>").unwrap();
    }
    corners.push_str("</trk>");
    let invalid = "<trk><trkpt lat='91' lon='0'/></trk>";

    for (method, gpx, chunk, turns) in [
        (Method::Put, track, 17, 1),
        (Method::Post, wrap, 1, 0),
        (Method::Post, spur, 7, 1),
        (Method::Put, &long, 254, 0),
        (Method::Put, &corners, 113, 2),
    ] {
        let ride = compare_plan(
            "/api/course",
            "course.dat",
            chunk,
            &[
                (method, gpx.as_bytes(), 200),
                (Method::Get, b"", 200),
                (Method::Put, invalid.as_bytes(), 422),
                (Method::Get, b"", 200),
            ],
            None,
        );
        assert_eq!(
            ride["turns"],
            json!({"source": "Stored", "count": turns, "complete": true})
        );
    }

    // The second body already contains a complete track when the link drops.
    let partial = format!("{spur} ");
    let retained = compare_plan(
        "/api/course",
        "course.dat",
        13,
        &[(Method::Put, track.as_bytes(), 200)],
        Some(partial.as_bytes()),
    );
    assert_eq!(retained["turns"]["source"], "Stored");

    // Repeated fixes exhaust the full-resolution finder. Keep only the new course.
    let stalled = format!(
        "<trk><trkpt lat='0' lon='0'/>{}<trkpt lat='.0035975' lon='.0036'/></trk>",
        "<trkpt lat='.0035975' lon='0'/>".repeat(2051)
    );
    let fallback = compare_plan(
        "/api/course",
        "course.dat",
        127,
        &[
            (Method::Put, track.as_bytes(), 200),
            (Method::Post, stalled.as_bytes(), 200),
        ],
        None,
    );
    assert_eq!(
        fallback["turns"],
        json!({"source": "Scan", "count": 1, "complete": true})
    );
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn binary_workout_over_phone() {
    use vana_domain::workout::{codec, fixtures::FTP_RAMP};
    let body = codec::encode(&FTP_RAMP);
    compare_plan(
        "/api/workouts",
        "workouts/today.vw",
        3,
        &[
            (Method::Put, &body, 200),
            (Method::Get, b"", 200),
            (Method::Delete, b"", 204),
            (Method::Delete, b"", 404),
            (Method::Get, b"", 200),
            (Method::Post, &body, 200),
            (Method::Put, b"VW", 422),
            (Method::Get, b"", 200),
        ],
        None,
    );
}

fn json(body: &str) -> Value {
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    }
}

fn compare_plan(
    path: &str,
    name: &str,
    chunk: usize,
    calls: &[(Method, &[u8], u16)],
    interrupted: Option<&[u8]>,
) -> Value {
    let mut sim = Sim::new();
    sim.fit_bulk(bulk::Presence::Ready);
    let mut sim = sim.boot();
    sim.format_files();
    sim.connect_phone();
    let mut input = Vec::new();
    let mut expected = Vec::new();
    for &(verb, body, code) in calls {
        let (status, response) = sim.phone_request(verb, path, body);
        assert_eq!(status, code, "{response}");
        expected.push((status, json(&response)));
        request(&mut input, verb, path, body, chunk);
    }
    let stored = sim.file(name).unwrap();
    let turns = sim.file("course-turns.dat");
    if let Some(body) = interrupted {
        request(&mut input, Method::Put, path, body, chunk);
        input.pop();
    }

    // @training adds a small formatted FILES volume beside the demo rides.
    let dir = env::temp_dir().join(format!("blood-plans-{chunk}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("card.img");
    let mut child = Command::new(blood_sim())
        .args(["--card", "@training", "--phone", "--save-card"])
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let output = child.wait_with_output().unwrap();
    let image = fs::read(&path);
    let trace = dir.join("start.trace");
    fs::write(&trace, "0 ACT\n100 SHOW\n").unwrap();
    let ride = Command::new(blood_sim())
        .arg(&trace)
        .args(["--ride", "--card"])
        .arg(&path)
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.success(), interrupted.is_none(), "{error}");
    if interrupted.is_some() {
        assert!(error.contains("incomplete phone request"), "{error}");
    }
    let mut wire = output.stdout.as_slice();
    for response in expected {
        assert_eq!(reply(&mut wire), response, "frame size {chunk}");
    }
    assert!(wire.is_empty());

    let image = image.unwrap();
    let (sectors, tail) = image.as_chunks::<512>();
    assert!(tail.is_empty());
    sim.device.bulk.restore(&bulk::Image {
        presence: bulk::Presence::Ready,
        sectors: sectors.len() as u64,
        entropy: 0,
        written: (0..).zip(sectors.iter().copied()).collect(),
    });
    assert_eq!(sim.file(name).unwrap(), stored);
    assert_eq!(sim.file("course-turns.dat"), turns, "frame size {chunk}");
    assert!(
        ride.status.success(),
        "{}",
        String::from_utf8_lossy(&ride.stderr)
    );
    serde_json::from_slice(&ride.stdout).unwrap()
}
