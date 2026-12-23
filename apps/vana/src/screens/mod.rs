#[cfg(any(test, feature = "invariants"))]
pub mod check;
pub(crate) mod data;
pub mod done;
pub mod format;
#[cfg(test)]
mod gallery;
pub mod home;
pub mod phone;
pub mod power;
pub mod profile;
pub mod ride;
pub mod rides;
pub mod routes;
pub mod segment;
pub mod sensors;
pub mod sheet;
pub mod sign;
pub mod touch;
pub mod workout;

#[cfg(test)]
mod tests {
    use vana_draw::{Device, limits::C606_BUTTONS, scaled::Scaled};

    /// The probe panel: 3/4, and taller than 3/4 of the C606.
    #[test]
    fn a_panel_taller_than_its_scale_lays_out() {
        let probe = Device::of(Scaled::of(180, 320), &C606_BUTTONS);
        assert_eq!(super::ride::map::ground_rect(&probe.scaled).height(), 281);
    }
}
