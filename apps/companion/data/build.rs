use std::{env, fs, path::Path};

fn main() {
    for input in [
        "app.contract",
        "app.forma",
        "today.contract",
        "app.json",
        "modules/vana/module.contract",
    ] {
        println!("cargo:rerun-if-changed=../{input}");
    }
    let (plan, records) = contract::compile_path_for_rust(Path::new("../app.contract"))
        .unwrap_or_else(|errors| panic!("{}", errors[0]));
    let options = contract::RustOptions {
        emit_json: true,
        ..Default::default()
    };
    let shapes = contract::rust_with_options(&plan, &records, &options).unwrap();
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("shapes.rs"),
        shapes,
    )
    .unwrap();
}
