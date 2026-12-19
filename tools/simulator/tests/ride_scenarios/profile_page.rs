//! PROFILE from Home: the rider sets FTP and age with the buttons, reads
//! the zones they give, and finds them again after turning off and on.
use super::*;

#[test]
fn a_profile_set_on_the_device_shows_its_zones_and_survives_turning_off() {
    let mut sim = rider();
    sim.open_profile_page();
    // Default profile: FTP 215 W, LTHR 185 bpm, no age or weight.
    sim.expect_text("215 W");
    sim.expect_text("0-118 W");
    sim.expect_text("259+ W");
    sim.expect_text("LTHR 185");
    sim.checkpoint("PROFILE at the defaults");

    // FTP is the third field. ACT edits it; each ACT is 5 W more.
    sim.press(Role::Move);
    sim.press(Role::Move);
    sim.press(Role::Act);
    for _ in 0..13 {
        sim.press(Role::Act);
    }
    sim.expect_text("280 W");
    sim.expect_text("0-154 W");
    sim.expect_text("337+ W");
    sim.checkpoint("FTP 280 and its zones");
    sim.press(Role::Back);

    // MOVE comes round past PHONE to AGE. An unset age starts at 35.
    sim.press(Role::Move);
    sim.press(Role::Move);
    sim.press(Role::Act);
    for _ in 0..7 {
        sim.press(Role::Act);
    }
    sim.expect_text("MAX HR 179");
    sim.expect_text("LTHR 161");
    sim.checkpoint("age 41 sets LTHR");
    sim.press(Role::Back);
    sim.press(Role::Back);
    assert!(sim.on_home(), "{}", sim.screen().text());
    let (_, set) = sim.command("PROFILE");
    assert!(
        set.starts_with("ftp=280 lthr=161 weight=0 age=41 "),
        "{set}"
    );

    // Turned off at once from Home's power sheet, before the save settles.
    sim.press(Role::Back);
    sim.press(Role::Act);
    sim.advance(seconds(2));
    assert!(sim.is_off(), "turned off");
    sim.turn_on();
    assert!(sim.on_home(), "{}", sim.screen().text());
    let (_, after) = sim.command("PROFILE");
    assert!(
        after.starts_with("ftp=280 lthr=161 weight=0 age=41 sex=- stored=current"),
        "{after}"
    );
    sim.open_profile_page();
    sim.expect_text("280 W");
    sim.expect_text("337+ W");
    sim.expect_text("MAX HR 179");
    sim.checkpoint("PROFILE after turning off and on");
}
