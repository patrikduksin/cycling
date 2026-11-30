use super::*;

#[test]
#[ignore = "minutes long: cargo t --run-ignored only"]
fn off_course_on_the_straight() {
    closes_raising(Bounds::off_course(), Some(Shape::Straight), &OFF_AND_BACK);
}

#[test]
#[ignore = "minutes long: cargo t --run-ignored only"]
fn times_on_the_straight() {
    closes(Bounds::times(), Some(Shape::Straight));
}

#[test]
#[ignore = "minutes long: cargo t --run-ignored only"]
fn times_on_the_l() {
    closes(Bounds::times(), Some(Shape::L));
}

#[test]
#[ignore = "minutes long: cargo t --run-ignored only"]
fn places_on_the_hairpin() {
    closes(Bounds::places(), Some(Shape::Hairpin));
}

#[test]
#[ignore = "minutes long: cargo t --run-ignored only"]
fn times_on_the_hairpin() {
    closes(Bounds::times(), Some(Shape::Hairpin));
}
