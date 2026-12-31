//! Only the firmware's profiles abort, which its no_std target needs.
const FIRMWARE: [&str; 2] = ["firmware", "firmware-dev"];
use std::path::Path;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn strategy(profiles: &toml::Table, name: &str) -> String {
    let profile = profiles.get(name).and_then(toml::Value::as_table);
    if let Some(panic) = profile
        .and_then(|p| p.get("panic"))
        .and_then(toml::Value::as_str)
    {
        return panic.to_owned();
    }
    let built_in = match name {
        "test" => Some("dev"),
        "bench" => Some("release"),
        _ => None,
    };
    match profile
        .and_then(|p| p.get("inherits"))
        .and_then(toml::Value::as_str)
        .or(built_in)
    {
        Some(parent) => strategy(profiles, parent),
        None => "unwind".into(),
    }
}

fn profiles() -> toml::Table {
    let manifest: toml::Table = std::fs::read_to_string(root().join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    manifest["profile"].as_table().unwrap().clone()
}

#[test]
fn every_profile_a_host_tool_builds_with_unwinds_and_only_the_firmwares_aborts() {
    let profiles = profiles();
    let names = ["dev", "release", "test", "bench"]
        .into_iter()
        .map(str::to_owned)
        .chain(profiles.keys().cloned());
    for name in names.filter(|name| !FIRMWARE.contains(&name.as_str())) {
        assert_eq!(
            strategy(&profiles, &name),
            "unwind",
            "[profile.{name}] aborts, so a replay that leaves the recorded world dies"
        );
    }
    let firmware = std::fs::read_to_string(root().join("packages/dev/src/firmware.rs")).unwrap();
    for name in FIRMWARE {
        assert_eq!(strategy(&profiles, name), "abort");
        assert!(
            firmware.contains(&format!("=> \"{name}\"")),
            "the firmware builds with --profile {name}"
        );
    }
}

#[test]
fn the_trace_tool_ships_in_a_profile_that_unwinds() {
    let launcher = std::fs::read_to_string(root().join("packages/dev/simulator/trace.sh")).unwrap();
    let shipped = launcher
        .split("--profile")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    assert_eq!(
        strategy(&profiles(), shipped),
        "unwind",
        "trace.sh ships the trace tool in [profile.{shipped}]"
    );
}
