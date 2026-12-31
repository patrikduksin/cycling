use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    // Relative to this package, so a worktree seeded with another checkout's
    // target dir watches its own files.
    let checkout = Path::new("../../..");
    let devices = firmware_build::devices(checkout).unwrap_or_else(|e| panic!("{e}"));
    for device in &devices {
        println!(
            "cargo::rerun-if-changed={}",
            device.root.join("device.toml").display()
        );
    }
    let test_models = checkout.join("packages/dev/simulator/models");
    println!("cargo::rerun-if-changed={}", test_models.display());
    println!(
        "cargo::rerun-if-changed={}",
        checkout
            .join("packages/dev/simulator/build-sources")
            .display()
    );
    let models = firmware_build::models(&devices, &test_models).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        out.join("limits.rs"),
        firmware_build::limits_rs(&devices, &models),
    )
    .expect("OUT_DIR is writable");
}
