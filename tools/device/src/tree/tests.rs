use serde_json::json;

use super::*;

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
        Place::Ride {
            medium: Medium::Bulk,
            id: 12,
            file: RideFile::Fit
        }
    );
    assert_eq!(
        place("internal/rides/ride-3.gpx").unwrap(),
        Place::Ride {
            medium: Medium::Internal,
            id: 3,
            file: RideFile::Gpx
        }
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
fn a_verb_an_area_lacks_says_why() {
    let ride = place("rides/ride-1.json").unwrap();
    let why = |verb, place: &Place| refusal(verb, place).unwrap_or_default();
    assert!(why("rm", &ride).contains("--export"));
    assert!(why("put", &Place::Log(Medium::Bulk)).contains("recorder"));
    assert!(why("get", &Place::Terrain).contains("--verify"));
    assert!(why("rm", &Place::Terrain).contains("no delete"));
    assert!(why("get", &Place::Name("traces/".into())).contains("directory"));
    assert!(why("ls", &ride).contains("ls rides/"));
    let file = Place::Name("workouts/today.vw".into());
    for (verb, place) in [
        ("ls", &Place::Root),
        ("ls", &Place::Name("traces/".into())),
        ("get", &ride),
        ("get", &file),
        ("put", &file),
        ("rm", &file),
        ("put", &Place::Terrain),
        ("rm", &Place::Log(Medium::Internal)),
    ] {
        assert_eq!(refusal(verb, place), None, "{verb} {place:?}");
    }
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
