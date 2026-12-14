use super::*;

/// The Android phone uses the bond the phone page already offers, then
/// reads status. The page still says iPhone: the link does not.
#[test]
fn an_android_phone_pairs_and_reads_status() {
    use device_api::server::Method;
    let mut sim = rider();
    sim.wait_usable();
    sim.open_phone_page();
    sim.expect_text("Open VANA on iPhone");
    sim.iphone_confirms();
    sim.advance(seconds(1));
    sim.iphone_bonds();
    sim.wait_for("iPhone paired", seconds(5)).unwrap();
    let (status, body) = sim.phone_request(Method::Get, "/api/status", b"");
    assert_eq!(status, 200, "{body}");
}
