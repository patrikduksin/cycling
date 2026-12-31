/// The built-in main page's stored nodes with `metric` in place of the
/// lower line's cadence.
pub(crate) fn main_with(metric: crate::compose::data::Metric) -> std::vec::Vec<u8> {
    use crate::compose::bench::{MAIN, MAIN_BYTES};
    use crate::compose::node::What;
    let cadence = What::Leaf {
        component: crate::compose::registry::VALUE,
        arg: crate::compose::data::Metric::Cadence as u8,
    };
    let at = MAIN
        .iter()
        .position(|node| node.what() == Some(cadence))
        .expect("the built-in shows cadence");
    let mut nodes = MAIN_BYTES.to_vec();
    nodes[at * 4 + 1] = metric as u8;
    nodes
}
