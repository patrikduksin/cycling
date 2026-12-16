use super::*;

fn paired_from_the_page(sim: &mut Sim) {
    sim.wait_usable();
    sim.open_phone_page();
    sim.expect_text("Open VANA on iPhone");
    let (status, phone) = sim.command("PHONE");
    assert_eq!(status, "OK", "{phone}");
    assert_eq!(status_field(&phone, "paired"), "none", "nothing bonded yet");
    sim.iphone_confirms();
    sim.advance(seconds(1));
    sim.expect_text("042917");
    let (_, phone) = sim.command("PHONE");
    assert_eq!(status_field(&phone, "link"), "confirming", "{phone}");
    assert_eq!(status_field(&phone, "digits"), "042917", "{phone}");
    sim.iphone_bonds();
    sim.wait_for("iPhone paired", seconds(5)).unwrap();
    let (_, phone) = sim.command("PHONE");
    assert_eq!(status_field(&phone, "paired"), "yes", "{phone}");
}

#[test]
fn the_rider_pairs_the_iphone_from_the_sheet_and_the_tick_closes_itself() {
    let mut sim = rider();
    sim.wait_usable();
    sim.open_phone_page();
    sim.checkpoint("the pairing window");
    sim.iphone_confirms();
    sim.advance(seconds(1));
    sim.checkpoint("the pairing digits");
    sim.iphone_bonds();
    sim.wait_for("iPhone paired", seconds(5)).unwrap();
    sim.checkpoint("iphone paired");
    sim.advance(seconds(4));
    assert!(sim.on_home(), "{}", sim.screen().text());

    sim.open_phone_page();
    sim.expect_text("Connected");
    sim.checkpoint("the paired page");
    sim.iphone_on_link(false);
    sim.advance(seconds(1));
    sim.press(Role::Act);
    sim.expect_text("Forget iPhone?");
    sim.press(Role::Act);
    sim.advance(seconds(1));
    let (_, phone) = sim.command("PHONE");
    assert_eq!(status_field(&phone, "paired"), "none", "{phone}");
    assert!(sim.on_home(), "{}", sim.screen().text());
}

/// A C606 whose touch panel fails never opens the swipe-down sheet: PROFILE's
/// PHONE row reaches the paired page, Forget and a new pairing by buttons.
#[test]
fn profile_s_phone_row_forgets_and_pairs_again_with_buttons_alone() {
    let mut sim = rider();
    paired_from_the_page(&mut sim);
    sim.advance(seconds(4));
    assert!(sim.on_home(), "{}", sim.screen().text());

    sim.open_profile_page();
    sim.expect_text("PHONE");
    sim.expect_text("CONNECTED");
    for _ in 0..3 {
        sim.press(Role::Move);
    }
    sim.checkpoint("PROFILE with the phone row focused");
    sim.press(Role::Act);
    sim.expect_text("Connected");
    sim.press(Role::Act);
    sim.expect_text("Forget iPhone?");
    sim.press(Role::Act);
    sim.advance(seconds(1));
    let (_, phone) = sim.command("PHONE");
    assert_eq!(status_field(&phone, "paired"), "none", "{phone}");
    assert!(sim.on_home(), "{}", sim.screen().text());

    sim.open_profile_page();
    sim.expect_text("NOT PAIRED");
    for _ in 0..3 {
        sim.press(Role::Move);
    }
    sim.press(Role::Act);
    sim.expect_text("Open VANA on iPhone");
    sim.iphone_confirms();
    sim.advance(seconds(1));
    sim.iphone_bonds();
    sim.wait_for("iPhone paired", seconds(5)).unwrap();
    let (_, phone) = sim.command("PHONE");
    assert_eq!(status_field(&phone, "paired"), "yes", "{phone}");
}

#[test]
fn back_on_the_window_keeps_the_device_unpaired() {
    let mut sim = rider();
    sim.wait_usable();
    sim.open_phone_page();
    sim.expect_text("Open VANA on iPhone");
    sim.press(Role::Back);
    sim.advance(seconds(1));
    assert!(sim.on_home(), "{}", sim.screen().text());
    let (_, phone) = sim.command("PHONE");
    assert_eq!(status_field(&phone, "paired"), "none", "{phone}");
}

fn a_phone_paired_from_the_page(redacting: bool) -> Vec<u8> {
    let mut sim = hashed();
    if redacting {
        sim.device.redact_secrets();
    }
    let mut sim = sim.boot();
    paired_from_the_page(&mut sim);
    sim.capture()
}

#[test]
fn a_redacted_bond_from_the_page_holds_no_key() {
    use shell_simulator::trace::secret::secrets;
    let capture = a_phone_paired_from_the_page(true);
    assert_eq!(secrets(&capture), [] as [&str; 0]);
    let replayed = Sim::replay(&capture);
    let report = replayed.device.report().unwrap();
    assert_eq!(report.first, None, "{report}");
    let faithful = report.faithful.clone().expect("a replay that ended");
    assert_eq!(faithful.ended, None, "{report}");
}
