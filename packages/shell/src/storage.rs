use device_api::capability::capability;
use device_api::storage::{OwnedFlash, Region};
use firmware_services::storage::{CAPACITY, Journal, Record};

/// `Flash(())` drops the medium's error so every medium fits one `dyn Settings`; the trace records that the load or save failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Journal(firmware_services::storage::Error<()>),
    /// The journal is valid but the preference schema cannot safely be replaced.
    UnrecognizedSettings,
}
impl<E> From<firmware_services::storage::Error<E>> for Error {
    fn from(error: firmware_services::storage::Error<E>) -> Self {
        use firmware_services::storage::Error as Journal;
        Self::Journal(match error {
            Journal::Flash(_) => Journal::Flash(()),
            Journal::PayloadTooLarge => Journal::PayloadTooLarge,
            Journal::OutputTooSmall => Journal::OutputTooSmall,
            Journal::ReadbackFailed => Journal::ReadbackFailed,
            Journal::UnrecognizedJournal => Journal::UnrecognizedJournal,
            Journal::UnsupportedGeometry => Journal::UnsupportedGeometry,
            Journal::NoRecord => Journal::NoRecord,
        })
    }
}
pub struct Loaded {
    pub settings: crate::preferences::Settings,
    pub source: crate::preferences::Source,
    pub sequence: Option<u32>,
    pub length: usize,
}

/// The shell's settings at the decoded level: what was loaded and what each
/// save made of it, never the journal's sectors, whose pick depends on the
/// medium. The settings hold the Wi-Fi password, so what carries them is
/// redacted.
#[capability(id = 19)]
pub trait Settings {
    #[request(redact)]
    fn load(&mut self) -> Result<Loaded, Error>;
    #[request(redact)]
    fn save(&mut self, settings: crate::preferences::Settings) -> Result<Record, Error>;
    /// Replace only the application's preferences in the stored record, so
    /// temporary display preferences are not persisted along with them.
    #[request]
    fn save_app(&mut self, app: crate::preferences::AppPreferences) -> Result<Record, Error>;
    /// Replace only the stored Wi-Fi, BLE, BLE profile and pairing settings,
    /// from `current`.
    #[request(redact)]
    fn save_connectivity(&mut self, current: crate::preferences::Settings)
    -> Result<Record, Error>;
    #[request]
    fn erase(&mut self) -> Result<(), Error>;
}

/// No application format or reclaim policy.
/// Calls are synchronous: the caller yields between bounded media operations.
/// Media programming/erase can suspend interrupts and acquisition. Callers
/// must retain transport loss detection and reset parsing after detected gaps.
/// A failed mutation is ambiguous; reconcile by reading, never blindly retry it.
pub struct Store<B> {
    journal: Journal<B>,
}

impl<B: OwnedFlash> Store<B> {
    pub fn new(backend: B) -> Self {
        Self {
            journal: Journal::new(backend, Region::Configuration),
        }
    }
}

impl<B: OwnedFlash> Settings for Store<B> {
    fn load(&mut self) -> Result<Loaded, Error> {
        let mut payload = [0u8; CAPACITY];
        let record = match self.journal.load(&mut payload) {
            Err(firmware_services::storage::Error::UnrecognizedJournal) => {
                return Ok(Loaded {
                    settings: crate::preferences::Settings::default(),
                    source: crate::preferences::Source::Foreign,
                    sequence: None,
                    length: 0,
                });
            }
            record => record?,
        };
        let bytes = record.map(|record| &payload[..record.length]);
        let (settings, source) = crate::preferences::decode(bytes);
        Ok(Loaded {
            settings,
            source,
            sequence: record.map(|r| r.sequence),
            length: record.map(|r| r.length).unwrap_or(0),
        })
    }

    fn save(&mut self, settings: crate::preferences::Settings) -> Result<Record, Error> {
        if self.load()?.source == crate::preferences::Source::Foreign {
            return Err(Error::UnrecognizedSettings);
        }
        match self.journal.save(&settings.encode()) {
            Ok(record) => Ok(record),
            Err(error) => match self.load() {
                Ok(Loaded {
                    settings: stored,
                    source: crate::preferences::Source::Current,
                    sequence: Some(sequence),
                    length,
                }) if stored == settings => Ok(Record { sequence, length }),
                _ => Err(error.into()),
            },
        }
    }

    fn save_app(&mut self, app: crate::preferences::AppPreferences) -> Result<Record, Error> {
        let mut settings = self.load()?.settings;
        settings.app = app;
        self.save(settings)
    }

    fn save_connectivity(
        &mut self,
        current: crate::preferences::Settings,
    ) -> Result<Record, Error> {
        let mut settings = self.load()?.settings;
        settings.wifi = current.wifi;
        settings.ble = current.ble;
        settings.ble_profile = current.ble_profile;
        settings.pairing = current.pairing;
        settings.bond = current.bond;
        self.save(settings)
    }

    fn erase(&mut self) -> Result<(), Error> {
        Ok(self.journal.erase()?)
    }
}

#[cfg(test)]
mod tests {
    use super::memory::Memory;
    use super::*;
    #[test]
    fn foreign_settings_are_readable_but_cannot_be_overwritten() {
        use crate::preferences::Settings;
        use crate::preferences::Source;
        let mut older = Settings::default().encode();
        older[7] -= 1;
        for payload in [
            b"cycling\x07".as_slice(),
            b"unrecognized".as_slice(),
            b"cycling\x01".as_slice(),
            b"cycling\x04".as_slice(),
            &older,
            &Settings::default().encode()[..100],
        ] {
            let mut journal = Journal::new(Memory::default(), Region::Configuration);
            journal.save(&Settings::default().encode()).unwrap();
            journal.save(payload).unwrap();
            let mut store = Store { journal };
            assert_eq!(store.load().unwrap().source, Source::Foreign);
            let before = store.journal.flash_mut().bytes;
            let operations = store.journal.flash_mut().operations;
            assert_eq!(
                store.save(Settings::default()),
                Err(Error::UnrecognizedSettings)
            );
            assert_eq!(store.journal.flash_mut().bytes, before);
            // Two scan reads plus a verified load; no mutation operation.
            assert_eq!(store.journal.flash_mut().operations - operations, 3);
        }
    }

    #[test]
    fn application_save_keeps_stored_preferences_and_refuses_unrecognized_records() {
        use crate::preferences::{AppPreferences, Settings};
        let mut journal = Journal::new(Memory::default(), Region::Configuration);
        let stored = Settings::new(75).unwrap();
        journal.save(&stored.encode()).unwrap();
        let mut store = Store { journal };
        let app = AppPreferences::new(&[1, 2, 3]).unwrap();
        store.save_app(app).unwrap();
        let loaded = store.load().unwrap().settings;
        assert_eq!(loaded.brightness, 75);
        assert_eq!(loaded.app, app);
        // Shell saves carry the application bytes forward.
        store.save(loaded.with_brightness(60).unwrap()).unwrap();
        assert_eq!(store.load().unwrap().settings.app, app);

        let mut journal = Journal::new(Memory::default(), Region::Configuration);
        journal.save(b"cycling\x07").unwrap();
        let mut store = Store { journal };
        assert_eq!(store.save_app(app), Err(Error::UnrecognizedSettings));
    }

    #[test]
    fn current_settings_and_missing_journal_remain_writable() {
        use crate::preferences::Settings;
        use crate::preferences::Source;
        for payload in [None, Some(Settings::default().encode().as_slice())] {
            let mut journal = Journal::new(Memory::default(), Region::Configuration);
            if let Some(payload) = payload {
                journal.save(payload).unwrap();
            }
            let mut store = Store { journal };
            let settings = Settings::new(75).unwrap();
            store.save(settings).unwrap();
            let loaded = store.load().unwrap();
            assert_eq!(loaded.source, Source::Current);
            assert_eq!(loaded.settings, settings);
        }
    }

    #[test]
    fn settings_saved_after_a_torn_first_save_load_after_reboot() {
        use crate::preferences::{Settings, Source};
        let mut journal = Journal::new(Memory::default(), Region::Configuration);
        journal.save(&Settings::new(40).unwrap().encode()).unwrap();
        let mut store = Store { journal };
        store.journal.flash_mut().bytes[0][20..24].fill(0xff);
        let torn = store.journal.flash_mut().bytes[0];
        assert_eq!(store.load().unwrap().source, Source::Missing);

        let settings = Settings::new(75).unwrap();
        store.save(settings).unwrap();

        let mut rebooted = Store::new(Memory {
            bytes: store.journal.flash_mut().bytes,
            operations: 0,
        });
        let loaded = rebooted.load().unwrap();
        assert_eq!(loaded.source, Source::Current);
        assert_eq!(loaded.settings, settings);
        assert_eq!(rebooted.journal.flash_mut().bytes[0], torn);
    }

    #[test]
    fn a_damaged_record_is_never_replaced_by_a_save() {
        use crate::preferences::tests::{Rng, arbitrary_settings, damage};
        use crate::preferences::{Source, decode};
        for seed in 0..300 {
            let mut rng = Rng::new(seed);
            let stored = arbitrary_settings(&mut rng).encode().to_vec();
            let payload = damage(&mut rng, stored);
            if decode(Some(&payload)).1 != Source::Foreign {
                continue;
            }
            let mut journal = Journal::new(Memory::default(), Region::Configuration);
            journal.save(&payload).unwrap();
            let mut store = Store { journal };
            let before = store.journal.flash_mut().bytes;
            let edit = arbitrary_settings(&mut rng);
            assert_eq!(
                store.save(edit),
                Err(Error::UnrecognizedSettings),
                "seed {seed}"
            );
            assert_eq!(
                store.save_app(edit.app),
                Err(Error::UnrecognizedSettings),
                "seed {seed}"
            );
            assert_eq!(store.journal.flash_mut().bytes, before, "seed {seed}");
        }
    }
    #[test]
    fn settings_takes_the_next_capability_id_and_redacts_what_carries_secrets() {
        use device_api::capability::{ALL, Kind};
        assert_eq!(CAPABILITY_SETTINGS.id, ALL.last().unwrap().id + 1);
        let request = Kind::Request {
            refreshes: false,
            repeats: false,
        };
        let declared = CAPABILITY_SETTINGS
            .methods
            .iter()
            .map(|method| (method.name, method.kind, method.redacted));
        assert!(declared.eq([
            ("load", request, true),
            ("save", request, true),
            ("save_app", request, false),
            ("save_connectivity", request, true),
            ("erase", request, false),
        ]));
    }
}

#[cfg(test)]
mod memory;
pub mod recorded;
