pub mod course;
pub mod hidden;
pub mod library;
pub mod on_phone;
pub mod segments;

pub const RETRY_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardRefused;

pub(crate) trait CardError: Copy {
    fn media(self) -> Option<device_api::bulk::Error>;
}

macro_rules! card_error {
    ($error:ty) => {
        impl $crate::kept::CardError for $error {
            fn media(self) -> Option<device_api::bulk::Error> {
                use firmware_services::{files, volume};
                match self {
                    Self::Volume(volume::Error::Media(error))
                    | Self::Files(files::Error::Media(error)) => Some(error),
                    _ => None,
                }
            }
        }
    };
}
pub(crate) use card_error;

pub(crate) fn refusal(error: impl CardError) -> Result<(), CardRefused> {
    use device_api::bulk::Error::*;
    match error.media() {
        Some(Failed | Range) => Err(CardRefused),
        _ => Ok(()),
    }
}

/// Why a file on FILES could not be read or written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    /// No card, no FILES volume or no formatted file store: nothing to keep
    /// the file in.
    Unavailable,
    /// The medium failed this time; trying again may work.
    Media,
    /// A file is there but does not decode.
    Damaged,
    /// The file is of another version: kept, and never written over.
    Foreign,
    /// The store has no room for the file.
    Full,
}

impl core::fmt::Debug for StoreError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // A derived Debug is a switch table, which the C606 keeps in internal RAM.
        static NAMES: [&str; 5] = ["Unavailable", "Media", "Damaged", "Foreign", "Full"];
        f.write_str(NAMES[*self as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::StoreError::*;

    #[test]
    fn a_store_error_debugs_as_its_variant_name() {
        let names = [Unavailable, Media, Damaged, Foreign, Full].map(|e| std::format!("{e:?}"));
        assert_eq!(
            names,
            ["Unavailable", "Media", "Damaged", "Foreign", "Full"]
        );
    }
}
