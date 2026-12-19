//! What the PROFILE page shows: the rider's age, weight and FTP, the field
//! being edited, the power zones and heart rates they give, and whether a
//! phone is paired: its row opens the phone page, whose Forget unpairs it
//! with buttons alone.
use crate::compose::builtin::ScreenId;
use crate::screens::sheet::PhoneRow;
use core::fmt::Write;
use vana_domain::ride::rider::{AGE_YEARS, Rider, WEIGHT_KG};
use vana_domain::ride::zones::{
    POWER_ZONE_NAMES, POWER_ZONES, TrainingProfile, max_heart_from_age,
};
use vana_draw::text::Text;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Age,
    Weight,
    Ftp,
    /// Not edited here: ACT opens the phone page.
    Phone,
}

impl Field {
    pub const ALL: [Self; 4] = [Self::Age, Self::Weight, Self::Ftp, Self::Phone];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Age => "AGE",
            Self::Weight => "WEIGHT",
            Self::Ftp => "FTP",
            Self::Phone => "PHONE",
        }
    }

    pub const fn unit(self) -> &'static str {
        match self {
            Self::Age => "",
            Self::Weight => " KG",
            Self::Ftp => " W",
            Self::Phone => "",
        }
    }

    /// The lowest and highest value, and one step.
    pub const fn range(self) -> (u16, u16, u16) {
        match self {
            Self::Age => (*AGE_YEARS.start() as u16, *AGE_YEARS.end() as u16, 1),
            Self::Weight => (*WEIGHT_KG.start() as u16, *WEIGHT_KG.end() as u16, 1),
            Self::Ftp => (
                *TrainingProfile::FTP_WATTS.start(),
                *TrainingProfile::FTP_WATTS.end(),
                5,
            ),
            Self::Phone => (0, 0, 1),
        }
    }

    /// `value` is within the field's range.
    pub fn holds(self, value: u16) -> bool {
        let (low, high, _) = self.range();
        (low..=high).contains(&value)
    }

    /// Where a field the rider never set starts.
    const fn first(self) -> u16 {
        match self {
            Self::Age => 35,
            Self::Weight => 75,
            Self::Ftp => TrainingProfile::DEFAULT.ftp_watts,
            Self::Phone => 0,
        }
    }

    /// `value` one step up or down onto the step's grid, held in range; an
    /// unset field starts at a typical value.
    pub fn step(self, value: Option<u16>, up: bool) -> u16 {
        let (low, high, step) = self.range();
        let Some(value) = value else {
            return self.first();
        };
        let next = if up {
            (value / step + 1) * step
        } else {
            value.div_ceil(step).saturating_sub(1) * step
        };
        next.clamp(low, high)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Shown {
    pub age: Option<u8>,
    pub weight: Option<u8>,
    pub ftp: u16,
    pub lthr: u16,
    pub editing: Option<Field>,
    pub phone: PhoneRow,
}

impl Shown {
    pub fn of(profile: TrainingProfile, rider: Rider, editing: Option<Field>) -> Self {
        Self {
            age: rider.age_years(),
            weight: rider.weight_kg(),
            ftp: profile.ftp_watts,
            lthr: profile.lthr_bpm,
            editing,
            phone: PhoneRow::NotPaired,
        }
    }

    pub const fn with_phone(mut self, phone: PhoneRow) -> Self {
        self.phone = phone;
        self
    }

    pub const fn screen(self) -> ScreenId {
        match self.editing {
            Some(_) => ScreenId::ProfileEdit,
            None => ScreenId::ProfileView,
        }
    }

    pub fn value(self, field: Field) -> Option<u16> {
        match field {
            Field::Age => self.age.map(u16::from),
            Field::Weight => self.weight.map(u16::from),
            Field::Ftp => Some(self.ftp),
            Field::Phone => None,
        }
    }

    /// The field's value with its unit, `--` while unset.
    pub fn write(self, field: Field, out: &mut Text<12>) {
        if field == Field::Phone {
            let _ = out.push_str(match self.phone {
                PhoneRow::NotPaired => "NOT PAIRED",
                PhoneRow::Paired => "PAIRED",
                PhoneRow::Connected => "CONNECTED",
            });
            return;
        }
        let _ = match self.value(field) {
            Some(value) => write!(out, "{value}{}", field.unit()),
            None => out.push_str("--"),
        };
    }

    /// Zone `zone` (0 for Z1) as `Z1`, its TrainerRoad name and its watts:
    /// `0-118 W`, or `259+ W` for the open top zone.
    pub fn zone(self, zone: usize) -> (Text<4>, &'static str, Text<12>) {
        let profile = TrainingProfile {
            ftp_watts: self.ftp,
            lthr_bpm: self.lthr,
        };
        let tops = profile.power_tops();
        let low = zone.checked_sub(1).map_or(0, |below| tops[below] + 1);
        let (mut tag, mut watts) = (Text::new(), Text::new());
        let _ = write!(tag, "Z{}", zone + 1);
        let _ = match tops.get(zone) {
            Some(top) => write!(watts, "{low}-{top} W"),
            None => write!(watts, "{low}+ W"),
        };
        (tag, POWER_ZONE_NAMES[zone.min(POWER_ZONES - 1)], watts)
    }

    /// The age-predicted maximum heart rate, once the age is set.
    pub fn max_heart(self) -> Option<u16> {
        self.age.map(max_heart_from_age)
    }

    /// `MAX HR 179  LTHR 161` once the age is set, else the LTHR alone.
    pub fn heart(self, out: &mut Text<24>) {
        if let Some(max) = self.max_heart() {
            let _ = write!(out, "MAX HR {max}  ");
        }
        let _ = write!(out, "LTHR {}", self.lthr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_lands_on_its_grid_and_holds_the_range() {
        assert_eq!(Field::Ftp.step(Some(215), true), 220);
        assert_eq!(Field::Ftp.step(Some(215), false), 210);
        assert_eq!(Field::Ftp.step(Some(213), true), 215);
        assert_eq!(Field::Ftp.step(Some(213), false), 210);
        assert_eq!(Field::Ftp.step(Some(600), true), 600);
        assert_eq!(Field::Ftp.step(Some(50), false), 50);
        assert_eq!(Field::Age.step(Some(99), true), 99);
        assert_eq!(Field::Age.step(Some(10), false), 10);
        assert_eq!(Field::Weight.step(Some(72), true), 73);
        assert_eq!(Field::Weight.step(Some(30), false), 30);
        assert_eq!(Field::Age.step(None, false), 35);
        assert_eq!(Field::Weight.step(None, true), 75);
    }

    #[test]
    fn the_zones_read_trainerroad_s_watts_at_ftp_215() {
        let shown = Shown::of(TrainingProfile::DEFAULT, Rider::new(), None);
        let zones: std::vec::Vec<_> = (0..POWER_ZONES)
            .map(|zone| {
                let (tag, name, watts) = shown.zone(zone);
                std::format!("{} {name} {}", tag.as_str(), watts.as_str())
            })
            .collect();
        assert_eq!(
            zones,
            [
                "Z1 RECOVERY 0-118 W",
                "Z2 ENDURANCE 119-161 W",
                "Z3 TEMPO 162-187 W",
                "Z4 SWEET SPOT 188-202 W",
                "Z5 THRESHOLD 203-226 W",
                "Z6 VO2 MAX 227-258 W",
                "Z7 ANAEROBIC 259+ W",
            ]
        );
    }
}
