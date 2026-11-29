use crate::compose::builtin::ScreenId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shown {
    Window,
    Digits(u32),
    Done,
    Paired { connected: bool },
    Forget,
}

impl Shown {
    pub const fn screen(self) -> ScreenId {
        match self {
            Self::Window => ScreenId::PhoneWindow,
            Self::Digits(_) => ScreenId::PhoneDigits,
            Self::Done => ScreenId::PhoneDone,
            Self::Paired { .. } => ScreenId::PhonePaired,
            Self::Forget => ScreenId::ForgetPhone,
        }
    }
}
