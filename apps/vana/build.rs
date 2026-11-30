use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

const FEATURES_THAT_CHANGE_NO_PASS: [&str; 3] = ["default", "invariants", "testing"];

/// Script tiles VANA carries to test and benchmark its runtime: each
/// `guests/<name>.rs` but the shared `vana.rs` becomes `<name>.wasm`.
const GUESTS: [&str; 15] = [
    "bench",
    "countdown",
    "trend",
    "runaway",
    "spin",
    "outside",
    "wide",
    "ctor",
    "rightedge",
    "nullslice",
    "widths",
    "fill",
    "ringleft",
    "flat",
    "chatty",
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let features: Vec<String> = std::env::vars()
        .filter_map(|(name, _)| name.strip_prefix("CARGO_FEATURE_").map(str::to_lowercase))
        .filter(|name| !FEATURES_THAT_CHANGE_NO_PASS.contains(&name.as_str()))
        .collect();
    println!("cargo::metadata=features={}", features.join(","));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    limits(&out);
    web_client(&out);
    guests();
}

/// `screens::limits` from every device manifest and simulator test model.
fn limits(out: &Path) {
    // Relative to this package, so a worktree seeded with another checkout's
    // target dir watches its own files.
    let checkout = Path::new("../..");
    let devices =
        firmware_build::devices(&checkout.join("devices")).unwrap_or_else(|e| panic!("{e}"));
    for device in &devices {
        println!(
            "cargo::rerun-if-changed={}",
            device.root.join("device.toml").display()
        );
    }
    let test_models = checkout.join("tools/simulator/models");
    println!("cargo::rerun-if-changed={}", test_models.display());
    let models = firmware_build::models(&devices, &test_models).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        out.join("limits.rs"),
        firmware_build::limits_rs(&devices, &models),
    )
    .expect("OUT_DIR is writable");
}

/// The phone web client the device serves: `web/src/index.html` holds the
/// whole client (markup, style and script inline), so the device answers one
/// request with one flash-resident file. Fixed level and no timestamp, so the
/// output is the same on every build.
fn web_client(out: &Path) {
    /// The device keeps this in flash; the budget leaves room for the firmware.
    const BUDGET: usize = 200 * 1024;
    let source = Path::new("web/src/index.html");
    println!("cargo::rerun-if-changed={}", source.display());
    let page = std::fs::read(source).expect("web/src/index.html");
    let mut gzip = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::best());
    gzip.write_all(&page).expect("gzip into memory");
    let compressed = gzip.finish().expect("gzip into memory");
    assert!(
        compressed.len() <= BUDGET,
        "the web client is {} bytes gzipped, over the {BUDGET} byte budget",
        compressed.len()
    );
    std::fs::write(out.join("index.html.gz"), compressed).expect("OUT_DIR is writable");
}

/// Compiles each of [`GUESTS`] to wasm32, sized to the one page of linear
/// memory an instance is given, with its stack inside.
fn guests() {
    println!("cargo::rerun-if-changed=guests");
    println!("cargo::rerun-if-changed=src/compose/script/workload.rs");
    println!("cargo::rerun-if-env-changed=CYCLING_WASM_RUSTC");
    // The firmware build puts the Xtensa rustc first on PATH: the dev shell
    // names the one with the wasm32 target.
    let rustc = std::env::var("CYCLING_WASM_RUSTC").unwrap_or_else(|_| "rustc".into());
    let out = std::env::var("OUT_DIR").unwrap();
    for guest in GUESTS {
        let source = Path::new("guests").join(format!("{guest}.rs"));
        let wasm = Path::new(&out).join(format!("{guest}.wasm"));
        let status = Command::new(&rustc)
            .args(["--edition", "2024", "--crate-type", "cdylib"])
            .args(["--target", "wasm32-unknown-unknown"])
            .args([
                "-C",
                "opt-level=z",
                "-C",
                "panic=abort",
                "-C",
                "lto",
                "-C",
                "strip=symbols",
            ])
            .args([
                "-C",
                "link-arg=--initial-memory=65536",
                "-C",
                "link-arg=--max-memory=65536",
            ])
            .args(["-C", "link-arg=-zstack-size=16384"])
            // The runtime refuses bulk memory and reference types: a fill
            // or copy is one metered instruction however long. LLVM emits
            // memory.fill and memory.copy under `bulk-memory-opt`, which
            // rustc passes on with a warning.
            .args([
                "-C",
                "target-feature=-bulk-memory,-bulk-memory-opt,-reference-types",
            ])
            .arg("-o")
            .arg(&wasm)
            .arg(&source)
            .env_remove("RUSTC_WRAPPER")
            .status()
            .unwrap_or_else(|error| panic!("{rustc} for the script guests: {error}"));
        assert!(
            status.success(),
            "{} did not compile to wasm32",
            source.display()
        );
    }
}
