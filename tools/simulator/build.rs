use std::path::{Path, PathBuf};
use std::process::Command;

use firmware_build::Scope;

const BUILD_SOURCES: &str = include_str!("build-sources");

fn features() -> String {
    let names: Vec<String> = std::env::vars()
        .filter_map(|(name, _)| name.strip_prefix("CARGO_FEATURE_").map(str::to_owned))
        .collect();
    names.join(",")
}

/// Cargo reruns this script for a new rustc or feature set and otherwise only
/// on the rerun-if lines it prints, so the hash may take no other input.
fn main() {
    let root =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo")).join("../..");
    // Relative to this package, so a worktree seeded with another checkout's
    // target dir watches its own files.
    let checkout = Path::new("../..");
    for source in BUILD_SOURCES.lines().chain([".gitignore"]) {
        println!(
            "cargo::rerun-if-changed={}",
            checkout.join(source).display()
        );
    }
    let exclude = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ])
        .output()
        .expect("git runs");
    let exclude = PathBuf::from(String::from_utf8_lossy(&exclude.stdout).trim());
    // A path that does not exist reruns the script on every build.
    if exclude.is_file() {
        println!("cargo::rerun-if-changed={}", exclude.display());
    }
    models(checkout);
    let vana = std::env::var("DEP_VANA_FEATURES").expect("vana's build script names its features");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let build = firmware_build::toolchain(&rustc)
        .and_then(|toolchain| {
            firmware_build::name_build(&root, Scope::Sources, &features(), &vana, &toolchain)
        })
        .unwrap_or_else(|e| panic!("naming the simulator build: {e}"));
    println!("cargo::rustc-env=CYCLING_BUILD_HASH={}", build.name);
    println!("cargo::rustc-env=CYCLING_VANA_FEATURES={vana}");
}

/// `models` from every device manifest and test model.
fn models(checkout: &Path) {
    let devices =
        firmware_build::devices(&checkout.join("devices")).unwrap_or_else(|e| panic!("{e}"));
    for device in &devices {
        println!(
            "cargo::rerun-if-changed={}",
            device.root.join("device.toml").display()
        );
    }
    let models = firmware_build::models(&devices, &checkout.join("tools/simulator/models"))
        .unwrap_or_else(|e| panic!("{e}"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    std::fs::write(out.join("models.rs"), firmware_build::models_rs(&models))
        .expect("OUT_DIR is writable");
}
