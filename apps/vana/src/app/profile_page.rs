//! The PROFILE page, where the rider sets age, weight and FTP on the device.
//! MOVE walks the fields and ACT edits the focused one; while it edits, ACT
//! steps it up, MOVE down and BACK is done. Each step is saved as the
//! terminal's `PROFILE` saves it, and an age sets LTHR from it. ACT on the
//! PHONE row opens the phone page, so a rider whose touch panel fails can
//! still reach Forget and pair again.
use super::Runtime;
use super::navigation::To;
use crate::compose::input::OnPage;
use crate::screens::profile::{Field, Shown};
use crate::screens::workout::Page;
use firmware_services::why;
use vana_domain::ride::rider::Rider;
use vana_domain::ride::zones::{TrainingProfile, lthr_from_age};

impl Runtime {
    pub(super) fn open_profile_page(&mut self) {
        self.profile_editing = None;
        self.navigation.go(To::Page(Page::Profile));
        // Shown, it would restore the focus it closed on (PHONE, back from
        // the phone page): it opens on AGE.
        self.compose_shown();
        self.composed_focus(crate::compose::input::Focus::default());
    }

    pub(super) fn profile_page_act(&mut self, act: OnPage, now: u64) {
        match step(self.profile_editing, self.profile_shown(), act) {
            Step::Stay => why!("profile.unowned", act),
            Step::Edit(editing) => self.profile_editing = editing,
            Step::Set(field, value) => self.set_profile(field, value, now),
            Step::Phone => {
                self.profile_editing = None;
                self.open_phone_page();
            }
            Step::Leave => {
                self.profile_editing = None;
                self.navigation.go(To::Home);
            }
        }
        self.display.redraw();
    }

    pub(super) fn profile_shown(&self) -> Shown {
        let preferences = &self.preferences;
        Shown::of(
            preferences.profile,
            preferences.options.rider,
            self.profile_editing,
        )
        .with_phone(self.phone_row())
    }

    /// Save `field` as `value` through the preferences, as `PROFILE` does.
    pub(super) fn set_profile(&mut self, field: Field, value: u16, now: u64) {
        why!("profile.set", field, value);
        let mut profile = self.preferences.profile;
        let mut body = self.preferences.options.rider.encode();
        let byte = u8::try_from(value).unwrap_or(u8::MAX);
        match field {
            Field::Ftp => profile.ftp_watts = value,
            Field::Weight => body[0] = byte,
            Field::Age => {
                body[1] = byte;
                profile.lthr_bpm = lthr_from_age(byte);
            }
            Field::Phone => return,
        }
        if let Some(rider) = Rider::decode(body) {
            let mut options = self.preferences.options;
            options.rider = rider;
            self.preferences.set_options(options, now);
        }
        if let Some(profile) = TrainingProfile::new(profile.ftp_watts, profile.lthr_bpm) {
            self.preferences.set(profile, now);
        }
    }
}

/// What a press on the page does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Stay,
    /// Edit this field, or none: back to walking them.
    Edit(Option<Field>),
    Set(Field, u16),
    /// Open the phone page.
    Phone,
    /// Back where the page opened from.
    Leave,
}

fn step(editing: Option<Field>, shown: Shown, act: OnPage) -> Step {
    match (editing, act) {
        (None, OnPage::Item(at)) => match Field::ALL.get(usize::from(at)) {
            Some(Field::Phone) => Step::Phone,
            Some(field) => Step::Edit(Some(*field)),
            None => Step::Stay,
        },
        (None, OnPage::Back) => Step::Leave,
        (Some(_), OnPage::Back) => Step::Edit(None),
        (Some(field), OnPage::More | OnPage::Less) => {
            let up = act == OnPage::More;
            Step::Set(field, field.step(shown.value(field), up))
        }
        _ => Step::Stay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_press_on_the_page_does_one_thing() {
        let rider = Rider::decode([72, 41, 0]).unwrap();
        let shown = Shown::of(TrainingProfile::DEFAULT, rider, None);
        let unset = Shown::of(TrainingProfile::DEFAULT, Rider::new(), None);
        let (age, weight, ftp) = (Some(Field::Age), Some(Field::Weight), Some(Field::Ftp));
        for (editing, shown, act, want) in [
            (None, shown, OnPage::Item(0), Step::Edit(age)),
            (None, shown, OnPage::Item(2), Step::Edit(ftp)),
            (None, shown, OnPage::Item(3), Step::Phone),
            (None, shown, OnPage::Item(4), Step::Stay),
            (None, shown, OnPage::Back, Step::Leave),
            (None, shown, OnPage::More, Step::Stay),
            (None, shown, OnPage::Less, Step::Stay),
            (ftp, shown, OnPage::More, Step::Set(Field::Ftp, 220)),
            (ftp, shown, OnPage::Less, Step::Set(Field::Ftp, 210)),
            (age, shown, OnPage::More, Step::Set(Field::Age, 42)),
            (weight, shown, OnPage::Less, Step::Set(Field::Weight, 71)),
            (age, unset, OnPage::Less, Step::Set(Field::Age, 35)),
            (weight, unset, OnPage::More, Step::Set(Field::Weight, 75)),
            (age, shown, OnPage::Back, Step::Edit(None)),
            (age, shown, OnPage::Item(1), Step::Stay),
            (age, shown, OnPage::Forget, Step::Stay),
        ] {
            assert_eq!(step(editing, shown, act), want, "{editing:?} {act:?}");
        }
    }
}
