use serde_json::json;

use super::*;

const ROOT: &str = "/checkout";

fn args(line: &str) -> Args {
    Args {
        words: line.split_whitespace().map(str::to_owned).collect(),
    }
}

fn parsed(line: &str) -> Result<Action> {
    action(Path::new(ROOT), args(line))
}

fn refused(line: &str) -> String {
    match parsed(line) {
        Ok(action) => panic!("{line} parsed as {action:?}"),
        Err(why) => why,
    }
}

#[test]
fn each_path_goes_to_the_area_that_holds_it() {
    assert_eq!(place("").unwrap(), Place::Root);
    assert_eq!(place("/").unwrap(), Place::Root);
    assert_eq!(place("terrain").unwrap(), Place::Terrain);
    assert_eq!(place("rides").unwrap(), Place::Log(Medium::Bulk));
    assert_eq!(place("/rides/").unwrap(), Place::Log(Medium::Bulk));
    assert_eq!(
        place("internal/rides/").unwrap(),
        Place::Log(Medium::Internal)
    );
    assert_eq!(
        place("rides/ride-12.fit").unwrap(),
        Place::Ride(Ride {
            medium: Medium::Bulk,
            id: 12,
            file: RideFile::Fit
        })
    );
    assert_eq!(
        place("internal/rides/ride-3.gpx").unwrap(),
        Place::Ride(Ride {
            medium: Medium::Internal,
            id: 3,
            file: RideFile::Gpx
        })
    );
    assert!(place("rides/ride-3.tcx").is_err());
    assert!(place("rides/ride-3").is_err());
    for name in [
        "rides/b3.workout",
        "workouts/today.vw",
        "traces/000071-0964a973.trace",
        "ridesx",
    ] {
        assert_eq!(place(name).unwrap(), Place::Name(name.into()));
    }
}

#[test]
fn a_verb_an_area_lacks_says_why_before_the_device_opens() {
    assert!(refused("rm rides/ride-1.json").contains("--export"));
    assert!(refused("rm rides/").contains("--export"));
    assert!(refused("put rides/").contains("recorder"));
    assert!(refused("get terrain").contains("--verify"));
    assert!(refused("rm terrain").contains("no delete"));
    assert!(refused("get traces/").contains("directory"));
    assert!(refused("ls rides/ride-1.json").contains("ls rides/"));
    assert!(refused("get /").contains("directory"));
    assert!(refused("cp a b").contains("verbs"));
    assert!(refused("rm workouts/today.vw extra").contains("one path"));
    assert!(refused("get workouts/today.vw --tag T").contains("--tag"));
    assert!(refused("ls --force").contains("--force"));
    assert!(refused("get rides/ --from e LOCAL").contains("into EXPORT"));
    assert!(refused("get rides/ --start-utc-ms soon").contains("milliseconds"));
    assert!(refused("ls --colour").contains("unknown option"));
}

#[test]
fn each_allowed_command_parses_to_one_action() {
    let here = |path: &str| Path::new(ROOT).join(path);
    assert_eq!(parsed("").unwrap(), Action::Device(OnDevice::LsRoot));
    assert_eq!(
        parsed("ls traces/").unwrap(),
        Action::Device(OnDevice::LsName("traces/".into()))
    );
    assert_eq!(
        parsed("get rides/ride-4.fit --start-utc-ms=5").unwrap(),
        Action::Device(OnDevice::GetRide {
            ride: Ride {
                medium: Medium::Bulk,
                id: 4,
                file: RideFile::Fit
            },
            local: here(".local/files/rides/ride-4.fit"),
            start_utc_ms: Some(5),
        })
    );
    assert_eq!(
        parsed("get internal/rides/ride-4.json --from=e out.json").unwrap(),
        Action::Here(Here::Ride {
            ride: Ride {
                medium: Medium::Internal,
                id: 4,
                file: RideFile::Json
            },
            export: "e".into(),
            local: "out.json".into(),
            start_utc_ms: None,
        })
    );
    assert_eq!(
        parsed("rm internal/rides/ --export=e").unwrap(),
        Action::Device(OnDevice::Clear {
            medium: Medium::Internal,
            export: "e".into()
        })
    );
}

#[test]
fn verify_writes_nothing_and_takes_no_write_flags() {
    assert_eq!(
        parsed("put terrain pack.bin --verify").unwrap(),
        Action::Device(OnDevice::VerifyTerrain {
            local: "pack.bin".into()
        })
    );
    for flag in ["--tag T", "--restart", "--force"] {
        let why = refused(&format!("put terrain pack.bin --verify {flag}"));
        assert!(why.contains("writes nothing"), "{why}");
    }
}

#[test]
fn put_refuses_a_store_directory_whatever_store_holds() {
    for name in ["traces/x", "traces/000071-0964a973.trace", "traces"] {
        assert!(
            refused(&format!("put {name} local")).contains("STORE"),
            "{name}"
        );
    }
    assert!(matches!(
        parsed("put workouts/today.vw local").unwrap(),
        Action::Device(OnDevice::PutName { .. })
    ));
}

#[test]
fn a_fit_through_the_host_exports_there_and_converts_here() {
    let root = Path::new(ROOT);
    let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_owned).collect() };
    let (export, fit) =
        fit_through_host(root, &words("get internal/rides/ride-2.fit --device c606")).unwrap();
    assert_eq!(export[..2], ["get", "internal/rides/"]);
    assert!(export[2].starts_with("/checkout/.local/exports/"));
    assert_eq!(
        fit,
        [
            "get",
            "internal/rides/ride-2.fit",
            "--device",
            "c606",
            "--from",
            &export[2]
        ]
    );
    for line in [
        "get rides/ride-2.json",
        "get rides/",
        "get rides/ride-2.fit --from e",
        "ls rides/",
    ] {
        assert_eq!(fit_through_host(root, &words(line)), None, "{line}");
    }
}

#[test]
fn an_export_of_one_log_does_not_answer_for_the_other() {
    let directory = std::env::temp_dir().join(format!("tree-export-{}", crate::nanos()));
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("ride-slots.bin"), []).unwrap();
    let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    std::fs::write(
        directory.join("manifest.json"),
        json!({"slot_size": 256, "upper_bound": 0, "raw_sha256": empty}).to_string(),
    )
    .unwrap();
    assert!(export_of(&directory, Medium::Internal).is_ok());
    let why = export_of(&directory, Medium::Bulk).unwrap_err();
    assert!(why.contains("internal journal, not rides/"), "{why}");
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn a_listing_shows_files_and_each_subdirectory_once() {
    let files = [
        json!({"name": "workouts/today.vw", "length": 83}),
        json!({"name": "rides/b3.workout", "length": 70}),
        json!({"name": "rides/b4.workout", "length": 70}),
        json!({"name": "bench.bin", "length": 9}),
    ];
    let top = children("", "FILES", &files);
    assert_eq!(
        top,
        [
            json!({"path": "workouts/", "area": "FILES", "files": 1}),
            json!({"path": "rides/", "area": "FILES", "files": 2}),
            json!({"path": "bench.bin", "area": "FILES", "length": 9}),
        ]
    );
    assert_eq!(
        children("rides/", "FILES", &files),
        [
            json!({"path": "rides/b3.workout", "area": "FILES", "length": 70}),
            json!({"path": "rides/b4.workout", "area": "FILES", "length": 70}),
        ]
    );
    assert_eq!(
        children("bench.bin", "FILES", &files),
        [json!({"path": "bench.bin", "area": "FILES", "length": 9})]
    );
    assert!(children("ride", "FILES", &files).is_empty());
}
