pub mod android_link;
pub mod ant;
pub mod artifacts;
pub mod bench;
pub mod bulk;
pub mod bundle;
pub mod compare;
pub mod corpus;
pub mod ddmin;
pub mod devices;
mod flows;
pub mod fuzz;
pub mod gps;
pub mod live;
pub mod logs;
/// Every device and test model as a `Model`, from their manifests (build.rs).
pub mod models {
    include!(concat!(env!("OUT_DIR"), "/models.rs"));
}
pub mod phone;
pub mod probe;
pub mod recording;
pub mod replay;
pub mod rides;
pub mod route;
pub mod screen;
pub mod session;
pub mod sim;
pub mod station;
pub mod storage;
pub mod trace;
pub mod twin;
pub mod world;
