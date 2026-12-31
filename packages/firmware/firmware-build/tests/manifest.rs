use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use firmware_build::{Error, Model, fitted_rs, models, parse, parse_test_model};

const B0: &str = r#"{ id = 0, role = "back", edge = "left", at = 250 }"#;
const B2: &str = r#"{ id = 2, role = "act", edge = "bottom", at = 783 }"#;
const SCREENS: &str = r#"screens = { offset = 0xD96000, size = 0x2000, within = "ota_1" }"#;
const VOLATILE_DATA: &str = "\n[owned]\ndata = { memory = \"psram\", size = 0x40000 }\n";

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn scratch() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "manifest-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn c606() -> String {
    fs::read_to_string(checkout().join("packages/firmware/c606/device.toml")).unwrap()
}

fn manifest_with(change: impl Fn(String) -> String) -> PathBuf {
    let root = scratch().join("c606");
    fs::create_dir_all(&root).unwrap();
    fs::copy(
        checkout().join("packages/firmware/c606/Cargo.toml"),
        root.join("Cargo.toml"),
    )
    .unwrap();
    fs::write(root.join("device.toml"), change(c606())).unwrap();
    root.join("device.toml")
}

fn model_with(change: impl Fn(String) -> String, name: &str) -> PathBuf {
    let path = scratch().join(format!("{name}.toml"));
    let bare =
        fs::read_to_string(checkout().join("packages/dev/simulator/models/bare.toml")).unwrap();
    fs::write(&path, change(bare)).unwrap();
    path
}

fn refused(result: Result<impl std::fmt::Debug, Error>, rule: &str) {
    match result {
        Err(Error(message)) => {
            assert!(message.contains(rule), "{message:?} does not name {rule:?}")
        }
        Ok(parsed) => panic!("accepted, expected {rule:?}: {parsed:?}"),
    }
}

fn more_buttons(count: usize) -> String {
    (0..count)
        .map(|i| format!("  {{ id = {}, edge = \"top\", at = 500 }},\n", 10 + i))
        .collect()
}

#[test]
fn the_c606_manifest_holds_its_build_and_every_range_is_durable_flash() {
    let device = parse(&checkout().join("packages/firmware/c606/device.toml")).unwrap();
    assert_eq!(device.name(), "c606");
    assert_eq!(device.features(None).unwrap(), "hardware");
    assert_eq!(
        device.features(Some("scripted-gnss")).unwrap(),
        "hardware,scripted-gnss"
    );
    refused(
        device.features(Some("nope")),
        "has no build variant \"nope\"",
    );
    assert_eq!(device.architecture().stack_start, "_stack_start_cpu0");
    assert!(device.owned.iter().all(|range| range.durable()));
    assert!(
        device
            .partition_csv()
            .ends_with("ota_0,app,ota_0,0x20000,0x73a000,\nota_1,app,ota_1,0x760000,0x73a000,\n")
    );
}

#[test]
fn a_manifest_that_breaks_a_rule_is_refused_naming_it() {
    type Change = Box<dyn Fn(String) -> String>;
    fn swap(from: &'static str, to: &'static str) -> Change {
        Box::new(move |t: String| t.replace(from, to))
    }
    let b2_line = format!("  {B2},\n");
    let cases: Vec<(Change, &str)> = vec![
        (
            Box::new(move |t: String| t.replace(&b2_line, "")),
            "at least 3 buttons",
        ),
        (swap("{ id = 2,", "{ id = 1,"), "share an id"),
        (
            swap("role = \"act\"", "role = \"back\""),
            "exactly one button",
        ),
        (swap(" role = \"act\",", ""), "exactly one button"),
        (swap("{ id = 2,", "{ id = 256,"), "integers from 0 to 255"),
        (swap("{ id = 2,", "{ id = -1,"), "integers from 0 to 255"),
        (
            swap("edge = \"bottom\"", "edge = \"front\""),
            "edge \"front\" must be one of left, right, top, bottom",
        ),
        (
            swap("at = 250", "at = 1001"),
            "at 1001 must be an integer from 0 to 1000",
        ),
        (swap("at = 250", "at = 0.25"), "at 0.25 must be an integer"),
        (swap(", at = 250", ""), "button 0 is missing: at"),
        (
            Box::new(|t: String| {
                t.replace(
                    &format!("  {B2},\n"),
                    &format!("  {B2},\n{}", more_buttons(6)),
                )
            }),
            "at most 8 buttons",
        ),
        (
            swap("\"VANA C606\"", "\"VANA C606 EXTRA L\""),
            "1 to 15 bytes",
        ),
        (swap("\"VANA C606\"", "\"\""), "1 to 15 bytes"),
        (swap("\"VANA C606\"", "\"VANA Ç606\""), "printable ASCII"),
        (
            swap("fit_product = 606", "fit_product = 65536"),
            "fit_product 65536 must be an integer",
        ),
        (
            swap("fit_product = 606", "fit_product = -1"),
            "fit_product -1 must be an integer",
        ),
        (
            swap("fit_product = 606\n", ""),
            "[device] is missing: fit_product",
        ),
        (
            swap("product = \"VANA C606\"\n", ""),
            "[device] is missing: product",
        ),
        (
            swap("shutdown = true\n", ""),
            "[fitted] is missing: shutdown",
        ),
        (
            swap("card = true\n", "card = true\nradio = true\n"),
            "[fitted] has unknown keys: radio",
        ),
        (
            swap("gps = true", "gps = \"yes\""),
            "[fitted] gps must be true or false",
        ),
        (
            Box::new(|t: String| t[..t.find("\n[fitted]").unwrap()].to_owned() + "\n"),
            "the manifest is missing: fitted",
        ),
        (
            swap(
                "offset = 0x1E000, size = 0x2000",
                "offset = 0x1E800, size = 0x1000",
            ),
            "erase sector",
        ),
        (
            swap(
                "offset = 0xD98000, size = 0x100000",
                "offset = 0xD98000, size = 0x101000",
            ),
            "overlap",
        ),
        (
            swap(
                "offset = 0x1E000, size = 0x2000",
                "offset = 0x1F000, size = 0x2000",
            ),
            "inside",
        ),
        (
            swap("within = \"coredump\"", "within = \"nvsx\""),
            "unknown partition",
        ),
        (
            swap(
                "size = 0x2000, within = \"ota_1\"",
                "size = 0x1000, within = \"ota_1\"",
            ),
            "close the slot",
        ),
        (swap("width = 240", "width = 170"), "3/4 scale"),
        (swap("height = 320", "height = 600"), "outside"),
        (
            swap("chip = \"esp32s3\"", "chip = \"esp32c6\""),
            "esp-hal feature",
        ),
        (
            swap("package = \"c606-firmware\"", "package = \"c607-firmware\""),
            "not the crate",
        ),
        (
            swap("\"scripted-gnss\" }", "\"no-such-feature\" }"),
            "not declared",
        ),
        (
            swap("name = \"c606\"", "name = \"c607\""),
            "match its directory",
        ),
        (
            swap("[panel]", "colour = \"red\"\n\n[panel]"),
            "unknown keys",
        ),
        (
            swap("size = 0x73A000 },\n]", "size = 0x739000 },\n]"),
            "equal size",
        ),
        (
            swap(
                "offset = 0xD000, size = 0x2000",
                "offset = 0xD000, size = 0x1000",
            ),
            "two sectors",
        ),
        (
            swap("subtype = \"ota_1\"", "subtype = \"ota_0\""),
            "ota_0 then ota_1",
        ),
        (
            Box::new(|t: String| {
                t.replace("within = \"ota_1\"", "within = \"coredump\"")
                    .replace("0xD98000", "0x10000")
                    .replace("0xD96000", "0x18000")
                    .replace("0xE98000", "0x1A000")
                    .replace("size = 0x100000", "size = 0x8000")
            }),
            "exactly one application slot",
        ),
        (
            swap("size = \"16MB\"", "size = \"16384KB\""),
            "whole number of MB",
        ),
        (
            swap(
                "data = { offset = 0xD98000, size = 0x100000, within = \"ota_1\" }",
                "data = { offset = 0x65A000, size = 0x100000, within = \"ota_0\" }",
            ),
            "exactly one application slot",
        ),
        (
            Box::new(|t: String| {
                t.replace(
                    "data = { offset = 0xD98000, size = 0x100000, within = \"ota_1\" }",
                    "data = { memory = \"psram\", size = 0x40000 }",
                )
                .replace(SCREENS, &SCREENS.replace("0xD96000", "0xE96000"))
                .replace("wifi = true", "wifi = false")
            }),
            "needs Wi-Fi",
        ),
    ];
    for (change, rule) in cases {
        refused(parse(&manifest_with(change)), rule);
    }
}

/// The simulator's build hash names its sources, and VANA's and the
/// simulator's build scripts rerun when that list changes: a new device's
/// manifest joins it.
#[test]
fn every_device_manifest_is_a_build_source() {
    let sources =
        fs::read_to_string(checkout().join("packages/dev/simulator/build-sources")).unwrap();
    let devices = firmware_build::devices(&checkout()).unwrap();
    assert!(devices.iter().any(|device| device.name() == "c606"));
    for device in devices {
        let manifest = device
            .root
            .strip_prefix(checkout())
            .unwrap()
            .join("device.toml");
        assert!(
            sources.lines().any(|line| Path::new(line) == manifest),
            "add {} to packages/dev/simulator/build-sources",
            manifest.display()
        );
    }
}

#[test]
fn the_rule_cases_start_from_a_manifest_that_passes() {
    assert_eq!(parse(&manifest_with(|t| t)).unwrap().name(), "c606");
}

#[test]
fn buttons_may_list_any_ids_in_any_order_up_to_eight_and_sit_anywhere_along_an_edge() {
    let listed = "  { id = 200, role = \"act\", edge = \"left\", at = 900 },\n  { id = 7, role = \"back\", edge = \"left\", at = 0 },\n  { id = 3, role = \"move\", edge = \"right\", at = 333 },\n";
    let path = manifest_with(|t| {
        let start = t.find(&format!("  {B0}")).unwrap();
        let end = t.find(&format!("  {B2},\n")).unwrap() + B2.len() + 4;
        format!("{}{listed}{}{}", &t[..start], more_buttons(5), &t[end..])
    });
    let ids: Vec<u64> = parse(&path)
        .unwrap()
        .model
        .buttons
        .iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(ids, [200, 7, 3, 10, 11, 12, 13, 14]);
    for at in [0, 333, 500, 1000] {
        let path = manifest_with(|t| t.replace(B0, &B0.replace("at = 250", &format!("at = {at}"))));
        assert_eq!(parse(&path).unwrap().model.buttons[0].at, at);
    }
}

#[test]
fn a_role_less_button_generates_none() {
    let path = manifest_with(|t| {
        t.replace(
            &format!("  {B2},\n"),
            &format!("  {B2},\n  {{ id = 9, edge = \"bottom\", at = 500 }},\n"),
        )
    });
    let fitted = fitted_rs(&parse(&path).unwrap()).unwrap();
    assert!(
        fitted.contains("Fixture { id: 9, role: None, edge: Side::Bottom, at: 500 },"),
        "{fitted}"
    );
}

#[test]
fn a_test_model_that_breaks_a_rule_is_refused_naming_it() {
    let b2_line = format!("  {B2},\n");
    let cases: Vec<(String, &str, &str)> = vec![
        (String::new(), "other", "match its file name"),
        (
            "[build]\nchip = \"esp32s3\"\n\n".into(),
            "bare",
            "unknown keys",
        ),
        ("drop-b2".into(), "bare", "at least 3 buttons"),
        ("width = 170".into(), "bare", "3/4 scale"),
        ("name = \"Bare\"".into(), "Bare", "must match"),
        ("name = \"virtual\"".into(), "virtual", "reserved"),
        ("drop-light".into(), "bare", "[fitted] is missing: light"),
        (
            "product = \"VANA BARE TOO LONG\"".into(),
            "bare",
            "1 to 15 bytes",
        ),
        ("no-wifi".into(), "bare", "needs Wi-Fi"),
        (
            "\n[owned]\ndata = { offset = 0x0, size = 0x1000, within = \"ota_1\" }\n".into(),
            "bare",
            "no flash",
        ),
        (
            VOLATILE_DATA.replace("\"psram\"", "\"sram\""),
            "bare",
            "psram\" or \"ram",
        ),
        (
            VOLATILE_DATA.replace("0x40000", "0x40800"),
            "bare",
            "whole 0x1000-byte erase sectors",
        ),
        (
            "\n[owned]\nspare = { memory = \"ram\", size = 0x1000 }\n".into(),
            "bare",
            "unknown keys: spare",
        ),
    ];
    for (change, name, rule) in cases {
        let b2_line = b2_line.clone();
        let path = model_with(
            move |t| match change.as_str() {
                "" => t,
                "drop-b2" => t.replace(&b2_line, ""),
                "drop-light" => t.replace("light = true\n", ""),
                "no-wifi" => t.replace("wifi = true", "wifi = false") + VOLATILE_DATA,
                "width = 170" => t.replace("width = 240", "width = 170"),
                "name = \"Bare\"" | "name = \"virtual\"" => t.replace("name = \"bare\"", &change),
                "product = \"VANA BARE TOO LONG\"" => t.replace("product = \"VANA BARE\"", &change),
                text if text.starts_with("[build]") => {
                    t.replace("[panel]", &format!("{text}[panel]"))
                }
                text => t + text,
            },
            name,
        );
        refused(parse_test_model(&path), rule);
    }
    assert_eq!(
        parse_test_model(&model_with(|t| t, "bare")).unwrap().name,
        "bare"
    );
}

#[test]
fn the_volatile_model_backs_its_data_with_memory_and_no_model_takes_a_device_name() {
    let checkout = checkout();
    let device = parse(&checkout.join("packages/firmware/c606/device.toml")).unwrap();
    let every: Vec<Model> = models(
        std::slice::from_ref(&device),
        &checkout.join("packages/dev/simulator/models"),
    )
    .unwrap();
    let volatile = every.iter().find(|m| m.name == "volatile").unwrap();
    assert!(volatile.memory.iter().all(|r| !r.durable()));
    assert_eq!(
        volatile
            .memory
            .iter()
            .map(|r| r.region())
            .collect::<Vec<_>>(),
        ["data", "configuration"]
    );

    let dir = model_with(|t| t.replace("name = \"bare\"", "name = \"c606\""), "c606")
        .parent()
        .unwrap()
        .to_owned();
    refused(models(&[device], &dir), "two models share a name: c606");
}
