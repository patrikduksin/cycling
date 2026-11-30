//! The linker script lives here rather than in `.cargo/config.toml` rustflags:
//! Cargo merges every config found up the directory tree, so a checkout nested
//! in another (such as an agent worktree) would pass `-Tlinkall.x` twice and
//! fail to link.
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=device.toml");
    let package = std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo");
    let device = firmware_build::parse(&Path::new(&package).join("device.toml"))
        .unwrap_or_else(|error| panic!("{error}"));
    let fitted = firmware_build::fitted_rs(&device).unwrap_or_else(|error| panic!("{error}"));
    let out = std::env::var_os("OUT_DIR").expect("set by cargo");
    std::fs::write(Path::new(&out).join("fitted.rs"), fitted).expect("OUT_DIR is writable");

    println!("cargo:rerun-if-env-changed=CYCLING_VANA_FEATURES");
    if let Ok(hashed) = std::env::var("CYCLING_VANA_FEATURES") {
        let built =
            std::env::var("DEP_VANA_FEATURES").expect("vana's build script names its features");
        let names = |list: &str| {
            let mut names: Vec<String> = list
                .split(',')
                .map(|name| name.trim().to_lowercase().replace('-', "_"))
                .filter(|name| !name.is_empty())
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            names(&hashed),
            names(&built),
            "cargo dev build hashed VANA features {hashed:?}, but cargo built VANA with {built:?}: name them in tools/xtask/src/firmware.rs"
        );
    }
    println!("cargo:rerun-if-env-changed=CYCLING_BUILD_DEV");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("xtensa") {
        println!("cargo:rustc-link-arg-bins=-Tlinkall.x");
        // Relaxation shortens calls and coalesces literals in the release
        // image; in a dev relink it costs more than everything else.
        if std::env::var("CYCLING_BUILD_DEV").as_deref() == Ok("1") {
            println!("cargo:rustc-link-arg-bins=-Wl,--no-relax");
        }
    }
}
