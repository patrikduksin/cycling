use crate::compose::builtin::ScreenId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shown {
    Window,
    /// The window, shut: foreign settings save no bond until `FORMAT
    /// FOREIGN`.
    Foreign,
    /// The window beside a bond: the bonded phone is disconnected until a
    /// new one pairs or the window shuts.
    PairNew,
    Digits(u32),
    Tick,
    Paired {
        connected: bool,
    },
    Forget,
}

impl Shown {
    pub const fn screen(self) -> ScreenId {
        match self {
            Self::Window | Self::Foreign => ScreenId::PhoneWindow,
            Self::PairNew => ScreenId::PhonePairNew,
            Self::Digits(_) => ScreenId::PhoneDigits,
            Self::Tick => ScreenId::PhoneDone,
            Self::Paired { .. } => ScreenId::PhonePaired,
            Self::Forget => ScreenId::ForgetPhone,
        }
    }
}
