#![no_std]
#![deny(clippy::undocumented_unsafe_blocks)]
#![no_main]
use c606_firmware as device;
mod app;
mod bringup;
mod commands;
mod logging;
mod trace;
mod world;
use device::drivers::boot_watch::{self, Boot};
use esp_backtrace as _;
esp_bootloader_esp_idf::esp_app_desc!();

/// Core 0: the board, the radios, acquisition and every interrupt. The app
/// core takes the rest of the board and runs the console (`app`).
#[esp_rtos::main]
async fn main(spawner: embassy_executor::Spawner) -> ! {
    use device::activity::Task;
    device::stack::Region::main().paint();
    device::activity::name_current(Task::Main).await;
    let (board, cores) = device::board::start(spawner).await;
    device::drivers::clock_rtc::restore(embassy_time::Instant::now().as_millis());
    let boot = esp_hal::rng::Rng::new().random();
    logging::init(boot);
    logging::metadata(false);
    device::activity::calibrate();
    device::activity::spawn(spawner, Task::Probe, device::cores::probe::run().unwrap());
    device::activity::spawn(spawner, Task::Watch, device::cores::watch::run().unwrap());
    boot_watch::boot(Boot::Cores);
    device::cores::start_app(cores, move |app| {
        device::activity::spawn(app, Task::Console, app::console(board, boot).unwrap())
    });
    core::future::pending().await
}
