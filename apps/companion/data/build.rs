fn main() {
    println!("cargo:rerun-if-env-changed=STRAVA_CLIENT_ID");
    println!("cargo:rerun-if-env-changed=STRAVA_CLIENT_SECRET");
    contract::build_rust(std::path::Path::new("../app.contract")).expect("contract rust");
}
