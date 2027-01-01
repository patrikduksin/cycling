use crate::blood_sim;
use firmware_services::checksum::Crc32;
use serde_json::Value;
use shell_simulator::models::C606;
use std::io::BufReader;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs};
use vana_draw::theme::rgb;

const SCENARIOS: &str = "../../firmware/blood/scenarios";

fn flags(name: &str) -> &'static [&'static str] {
    match name {
        "map" | "terrain" => &[
            "--ride",
            "--terrain",
            "../terrain/tests/data/farellones.terrain",
        ],
        "radar" | "pairing" | "map-course" | "auto-standby" | "charging" | "standby" => &["--ride"],
        "card" | "recent" => &["--card", "@demo"],
        "controls" | "phone" | "reconnect" | "ride-boot" | "climb" => {
            &["--ride", "--card", "@demo"]
        }
        "today" => &["--ride", "--card", "@training"],
        "stats" | "gestures" | "deck" => &["--ride", "--card", "@empty"],
        _ => &[],
    }
}

fn frame_crc(path: &Path) -> Result<u32, Box<dyn std::error::Error>> {
    let mut reader = png::Decoder::new(BufReader::new(fs::File::open(path)?)).read_info()?;
    let mut pixels = vec![0; C606.width * C606.height * 3];
    let info = reader.next_frame(&mut pixels)?;
    if (info.width as usize, info.height as usize) != (C606.width, C606.height)
        || info.color_type != png::ColorType::Rgb
        || info.bit_depth != png::BitDepth::Eight
    {
        return Err(format!("expected C606 RGB8, got {info:?}").into());
    }
    reader.finish()?;
    let mut crc = Crc32::new();
    for &[r, g, b] in pixels.as_chunks::<3>().0 {
        crc = crc.update(&rgb(r, g, b).to_le_bytes());
    }
    Ok(crc.finish())
}

fn frame_count(script: &str) -> usize {
    let mut events = script
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once(' ').map(|(_, command)| command.trim()));
    // The final event always emits a row.
    events.next_back();
    1 + events
        .filter(|event| matches!(*event, "SHOW" | "PROFILE"))
        .count()
}

#[test]
fn count_explicit_frames_and_implicit_final_only_once() {
    let trace = "0 PROFILE 200 160\n0 PROFILE\n1 SHOW\n  # 2 SHOW\n";
    assert_eq!(frame_count(trace), 2);
    assert_eq!(frame_count(&format!("{trace}10 TICK\n")), 3);
    assert_eq!(frame_count(""), 1);
}

fn check_trace(trace: &Path) {
    let name = trace.file_stem().unwrap().to_str().unwrap();
    let expected = frame_count(&fs::read_to_string(trace).unwrap());

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("blood-{name}-{}-{nonce}", std::process::id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).unwrap();
    let frames = dir.join("frames");
    let mut sim = Command::new(blood_sim());
    sim.current_dir(Path::new(SCENARIOS).parent().unwrap())
        .arg(format!("scenarios/{name}.trace"))
        .args(flags(name));
    let run = |cmd: &mut Command| {
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{cmd:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let plain = run(&mut sim);
    let framed = run(sim.arg("--frames").arg(&frames));
    assert!(plain == framed, "{name}: --frames changed stdout");
    assert_eq!(framed.lines().count(), expected, "{name}: JSON rows");
    assert_eq!(
        fs::read_dir(&frames).unwrap().count(),
        expected,
        "{name}: frame count"
    );
    for (i, line) in framed.lines().enumerate() {
        let index = i + 1;
        let row: Value =
            serde_json::from_str(line).unwrap_or_else(|e| panic!("{name} row {index}: {e}"));
        let crc = frame_crc(&frames.join(format!("{index}.png")))
            .unwrap_or_else(|e| panic!("{name} frame {index}: {e}"));
        assert_eq!(
            row["rgb565_crc32"],
            format!("{crc:08x}"),
            "{name} frame {index}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "packages/firmware/blood/check --reference"]
fn scenario_frames_match_json() {
    let mut traces: Vec<_> = fs::read_dir(SCENARIOS)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "trace"))
        .collect();
    assert!(!traces.is_empty());
    traces.sort();
    std::thread::scope(|scope| {
        for batch in traces.chunks(traces.len().div_ceil(4)) {
            scope.spawn(move || {
                for trace in batch {
                    check_trace(trace);
                }
            });
        }
    });
}
