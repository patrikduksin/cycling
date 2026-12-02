//! The chip's two cores and what each runs: the radio core owns the radios,
//! acquisition and every hardware interrupt; the app core runs the pass.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Core {
    Radio = 0,
    App = 1,
}

impl Core {
    pub const ALL: [Self; 2] = [Self::Radio, Self::App];

    /// The core running the caller.
    #[cfg(feature = "hardware")]
    pub fn current() -> Self {
        match esp_hal::system::Cpu::current() {
            esp_hal::system::Cpu::ProCpu => Self::Radio,
            esp_hal::system::Cpu::AppCpu => Self::App,
        }
    }
}
