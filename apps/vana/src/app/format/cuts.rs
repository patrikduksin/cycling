//! A wipe cut by power at any write, of the card or of the boot flash,
//! finishes at the next boot: every store it was for reads current or blank,
//! every other store keeps its bytes, and the intent settles. A cut before
//! the intent is recorded changes nothing. The image holds the card's volumes
//! and the boot flash's settings, ride journal and intent regions.

use super::*;
use crate::app::storage::{Health, StorageHealth};
use device_api::observation::Availability;
use device_api::storage::{Geometry, Region};
use firmware_services::storage::{Journal, RegionAccess};
use firmware_services::testing::{Media, Tear};
use firmware_services::volume::Table;
use std::collections::BTreeMap;
use std::vec::Vec;
use vana_domain::testing::{EraseTear, Rng};

const SECTOR: usize = 4096;
const CARD_SECTORS: u64 = 5_777_407;
const REGIONS: [(Region, usize); 3] = [
    (Region::Configuration, 2 * SECTOR),
    (Region::Data, 4 * SECTOR),
    (Region::Intent, 2 * SECTOR),
];
const FOREIGN_JOURNAL: &[u8] = b"RIDE\x01\0\0\0";
const FOREIGN_SETTINGS: &[u8] = b"another version";

/// The intent's own writes on a blank journal: the erase, the program and
/// the commit word of its begin. A cut there may leave the wipe unrecorded.
const INTENT_WRITES: u64 = 3;

fn slot(region: Region) -> Option<usize> {
    REGIONS.iter().position(|&(r, _)| r == region)
}

/// The boot flash as NOR: a program only clears bits, and a cut program
/// lands a prefix of its bytes and part of the next; a cut erase leaves
/// bits across its sector partly erased.
#[derive(Clone)]
struct Flash {
    bytes: [Vec<u8>; 3],
    mutations: u64,
    cut: Option<(u64, u64)>,
    off: bool,
}

enum Mutation {
    Whole,
    Cut(Rng),
}

impl Flash {
    fn new() -> Self {
        Self {
            bytes: REGIONS.map(|(_, size)| std::vec![0xff; size]),
            mutations: 0,
            cut: None,
            off: false,
        }
    }

    fn region(&mut self, region: Region) -> &mut Vec<u8> {
        &mut self.bytes[slot(region).expect("an owned region")]
    }

    fn contents(&self, region: Region) -> &[u8] {
        &self.bytes[slot(region).expect("an owned region")]
    }

    fn mutate(&mut self) -> Result<Mutation, ()> {
        if self.off {
            return Err(());
        }
        let at = self.mutations;
        self.mutations += 1;
        match self.cut {
            Some((cut, seed)) if cut == at => {
                self.off = true;
                Ok(Mutation::Cut(Rng::new(seed)))
            }
            _ => Ok(Mutation::Whole),
        }
    }
}

impl OwnedFlash for Flash {
    type Error = ();
    fn availability(&self, _: Region) -> Availability {
        Availability::Ready
    }
    fn geometry(&self, region: Region) -> Geometry {
        Geometry {
            capacity: slot(region).map_or(0, |i| REGIONS[i].1),
            program_size: 4,
            erase_size: SECTOR,
            durable: true,
        }
    }
    fn read(&mut self, region: Region, offset: usize, output: &mut [u8]) -> Result<(), ()> {
        if self.off {
            return Err(());
        }
        output.copy_from_slice(&self.region(region)[offset..offset + output.len()]);
        Ok(())
    }
    fn program(&mut self, region: Region, offset: usize, bytes: &[u8]) -> Result<(), ()> {
        let mutation = self.mutate()?;
        let stored = &mut self.region(region)[offset..offset + bytes.len()];
        let Mutation::Cut(mut tear) = mutation else {
            for (stored, new) in stored.iter_mut().zip(bytes) {
                *stored &= new;
            }
            return Ok(());
        };
        let landed = tear.below(bytes.len() as u64 + 1) as usize;
        for (i, (stored, new)) in stored.iter_mut().zip(bytes).enumerate() {
            *stored &= match i.cmp(&landed) {
                core::cmp::Ordering::Less => *new,
                core::cmp::Ordering::Equal => new | tear.byte(),
                core::cmp::Ordering::Greater => 0xff,
            };
        }
        Err(())
    }
    fn erase(&mut self, region: Region, offset: usize, length: usize) -> Result<(), ()> {
        let mutation = self.mutate()?;
        let stored = &mut self.region(region)[offset..offset + length];
        match mutation {
            Mutation::Whole => {
                stored.fill(0xff);
                Ok(())
            }
            Mutation::Cut(mut tear) => {
                EraseTear::draw(&mut tear).apply(stored);
                Err(())
            }
        }
    }
}

impl BootFlash for Flash {
    type Flash = Self;
    fn reservations(&mut self) -> AppStorage<'_, Self> {
        AppStorage::new(self)
    }
    fn erase_settings(&mut self) -> bool {
        settings(self).erase().is_ok()
    }
}

fn settings(flash: &mut Flash) -> Journal<RegionAccess<'_, Flash>> {
    Journal::new(
        RegionAccess::new(flash, Region::Configuration),
        Region::Configuration,
    )
}

/// What a wipe takes or keeps, compared byte for byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Table,
    Terrain,
    Rides,
    Files,
    Traces,
    Internal,
    Settings,
}

impl Part {
    const ALL: [Self; 7] = [
        Self::Table,
        Self::Terrain,
        Self::Rides,
        Self::Files,
        Self::Traces,
        Self::Internal,
        Self::Settings,
    ];

    /// The parts a wipe of `store` takes. A foreign table takes every
    /// volume with it.
    fn of(store: Store) -> &'static [Self] {
        match store {
            Store::Table => &[
                Self::Table,
                Self::Terrain,
                Self::Rides,
                Self::Files,
                Self::Traces,
            ],
            Store::Rides => &[Self::Rides],
            Store::Files | Store::Records => &[Self::Files],
            Store::Traces => &[Self::Traces],
            Store::Internal => &[Self::Internal],
            Store::Settings => &[Self::Settings],
        }
    }

    fn of_volume(name: Option<volume::Name>) -> Self {
        match name {
            Some(RIDES) => Self::Rides,
            Some(FILES) => Self::Files,
            Some(STORE) => Self::Traces,
            Some(TERRAIN) => Self::Terrain,
            _ => Self::Table,
        }
    }
}

#[derive(Clone)]
struct Device {
    flash: Flash,
    card: Media,
    access: CardAccess,
    table: Table,
    foreign_table: bool,
}

#[derive(Clone, Copy, Debug)]
enum Side {
    Card,
    Flash,
}

#[derive(Clone, Copy, Debug)]
enum Start {
    ActOnOffer,
    FormatConfirm,
    Clear,
}

impl Start {
    fn scope(self, foreign: &[Store]) -> Scope {
        match self {
            Self::ActOnOffer => Scope::of(foreign.iter().copied()).unwrap(),
            Self::FormatConfirm => Scope::every(CardAccess::Writable),
            Self::Clear => Scope::one(Store::Internal),
        }
    }
}

impl Device {
    /// Every card store formatted, a file and a terrain pack written and the
    /// settings saved, then each store in `foreign` rewritten as another
    /// version would leave it.
    fn used(foreign: &[Store]) -> Self {
        let mut card = Media::new(CARD_SECTORS);
        let table = volume::create(&mut card, &mut [0; 512]).unwrap();
        let mut device = Self {
            flash: Flash::new(),
            card,
            access: CardAccess::Writable,
            table,
            foreign_table: foreign.contains(&Store::Table),
        };
        let s = &mut [0u8; 512];
        vana_domain::ride::bulk::start(&mut device.volume(&RIDES), 1, s).unwrap();
        files::format(&mut device.volume(&FILES), 1, s).unwrap();
        let name = files::Name::new("workouts/a.vw").unwrap();
        files::write(&mut device.volume(&FILES), &name, b"host", s).unwrap();
        store::format(&mut device.volume(&STORE), 1, s).unwrap();
        let terrain = [7u8; 600];
        let spec = pack::Spec {
            length: terrain.len() as u64,
            crc: firmware_services::checksum::crc32(&terrain),
            tag: *b"CHILE-TERRAIN-V1",
            digest: [0; 32],
            stamp: 0,
        };
        let pack_volume = &mut device.volume(&TERRAIN);
        let mut writer = pack::begin(pack_volume, spec, s).unwrap();
        for (index, chunk) in terrain.chunks(512).enumerate() {
            let mut data = [0u8; 512];
            data[..chunk.len()].copy_from_slice(chunk);
            writer.write(pack_volume, index as u64, &data).unwrap();
        }
        writer.commit(pack_volume, s).unwrap();
        let record = firmware_shell::preferences::Settings::default().encode();
        settings(&mut device.flash).save(&record).unwrap();
        // Records writes into FILES, so it goes before FILES turns foreign.
        if foreign.contains(&Store::Records) {
            device.make_foreign(Store::Records);
        }
        for &store in foreign.iter().filter(|&&store| store != Store::Records) {
            device.make_foreign(store);
        }
        device
    }

    fn volume(&mut self, name: &volume::Name) -> Volume<'_, Media> {
        Volume::new(&mut self.card, self.table.find(name).unwrap())
    }

    fn make_foreign(&mut self, store: Store) {
        let mut reseal = |name: Option<&volume::Name>, copies: [u64; 2], byte: usize| {
            let start = name.map_or(0, |name| self.table.find(name).unwrap().start);
            for copy in copies {
                let mut sector = self.card.get(start + copy);
                sector[byte] = 1;
                firmware_services::sealed::seal(&mut sector);
                self.card.set(start + copy, sector);
            }
        };
        match store {
            Store::Table => reseal(None, [0, 1], volume::VERSION_AT),
            Store::Rides => reseal(Some(&RIDES), [0, 1], 5),
            Store::Files => reseal(Some(&FILES), [0, 32], 16),
            Store::Traces => reseal(Some(&STORE), [0, 32], 16),
            Store::Records => {
                let version = vana_domain::workout::history::VERSION + 1;
                let name = files::Name::new("rides/b1.workout").unwrap();
                let record = [b'V', b'W', b'K', b'O', version, 0];
                files::write(&mut self.volume(&FILES), &name, &record, &mut [0; 512]).unwrap();
            }
            Store::Internal => self.flash.region(Region::Data)[..FOREIGN_JOURNAL.len()]
                .copy_from_slice(FOREIGN_JOURNAL),
            Store::Settings => {
                settings(&mut self.flash).save(FOREIGN_SETTINGS).unwrap();
            }
        }
    }

    fn power_on(&mut self) {
        self.flash.off = false;
        self.flash.cut = None;
        self.card.reboot();
    }

    fn cut_at(&mut self, side: Side, at: u64, rng: &mut Rng) {
        match side {
            Side::Card => {
                let tear = match rng.below(3) {
                    0 => Tear::Old,
                    1 => Tear::Prefix(rng.range(1, 511) as usize),
                    _ => Tear::New,
                };
                self.card.cut = Some((at, tear));
            }
            Side::Flash => self.flash.cut = Some((self.flash.mutations + at, rng.next())),
        }
    }

    fn writes(&self, side: Side) -> u64 {
        match side {
            Side::Card => self.card.writes,
            Side::Flash => self.flash.mutations,
        }
    }

    fn off(&self) -> bool {
        self.card.off || self.flash.off
    }

    /// Run the wipe's stages, one write call a pass, until it ends or power
    /// goes.
    fn run(&mut self, mut format: Format) -> Format {
        while let Format::Running {
            stage,
            scope,
            resumed,
            ..
        } = format
        {
            if self.off() {
                return format;
            }
            let event = write(
                stage,
                scope,
                resumed,
                self.access,
                &mut self.flash,
                &mut self.card,
                0,
            );
            format = step(format, event, false).0;
        }
        format
    }

    /// The stores a boot would offer to wipe: the card's as `StorageHealth`
    /// reads them, the boot flash's by the marks `make_foreign` leaves.
    fn foreign(&mut self) -> Option<Scope> {
        let card = StorageHealth::read_card(&mut self.card);
        let internal = self
            .flash
            .contents(Region::Data)
            .starts_with(FOREIGN_JOURNAL);
        let settings = matches!(
            settings(&mut self.flash).load(&mut [0; SECTOR]),
            Ok(Some(record)) if record.length == FOREIGN_SETTINGS.len()
        );
        let on_card = card
            .iter()
            .filter(|&(store, health)| store.on_card() && health == Health::Foreign)
            .map(|(store, _)| store);
        let flash = [(Store::Internal, internal), (Store::Settings, settings)]
            .into_iter()
            .filter(|&(_, foreign)| foreign)
            .map(|(store, _)| store);
        Scope::of(on_card.chain(flash))
    }

    fn boot(&mut self) -> Format {
        let found = intent::at_boot(self.flash.reservations().intent());
        let format = step(Format::Unread, Event::IntentAtBoot(found), false).0;
        let read = Event::Read {
            foreign: self.foreign(),
            hub: true,
            card: self.access,
        };
        let format = step(format, read, false).0;
        self.run(format)
    }

    fn begin(&mut self, start: Start) -> Format {
        let format = match start {
            Start::ActOnOffer => {
                let format = self.boot();
                assert!(matches!(format, Format::Offered { .. }), "{format:?}");
                let format = step(format, Event::Drawn(0), false).0;
                let act = Event::Report {
                    button: Role::Act,
                    held: false,
                    at: HOLD_GAP_MS,
                };
                step(format, act, false).0
            }
            Start::FormatConfirm | Start::Clear => {
                let scope = start.scope(&[]);
                let clear = matches!(start, Start::Clear).then_some(1);
                step(Format::Idle, Event::Confirm { scope, clear }, false).0
            }
        };
        self.run(format)
    }

    /// Each part's bytes: the card's written sectors by volume, and the
    /// settings and ride journal regions.
    fn parts(&self) -> BTreeMap<Part, Vec<(u64, firmware_services::testing::Sector)>> {
        let mut parts: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (&sector, bytes) in &self.card.written {
            let volume = self
                .table
                .volumes()
                .find(|v| (v.start..v.start + v.sectors).contains(&sector));
            let part = Part::of_volume(volume.map(|v| v.name));
            parts.entry(part).or_default().push((sector, *bytes));
        }
        parts
    }

    fn same_as(&self, other: &Device, part: Part) -> bool {
        match part {
            Part::Internal => {
                self.flash.contents(Region::Data) == other.flash.contents(Region::Data)
            }
            Part::Settings => {
                let region = Region::Configuration;
                self.flash.contents(region) == other.flash.contents(region)
            }
            _ => self.parts().get(&part) == other.parts().get(&part),
        }
    }
}

fn assert_finished(
    device: &mut Device,
    before: &Device,
    scope: Scope,
    unrecorded: bool,
    what: &str,
) {
    let mutations = device.flash.mutations;
    let found = intent::at_boot(device.flash.reservations().intent());
    assert_eq!(found, Found::Idle, "{what}: the intent settled");
    assert_eq!(
        device.flash.mutations, mutations,
        "{what}: read without a write"
    );
    if Part::ALL.iter().all(|&part| device.same_as(before, part)) {
        assert!(unrecorded, "{what}: the wipe wrote nothing");
        return;
    }
    // A current table stays, and with it the terrain pack.
    let gone: Vec<Part> = Store::ALL
        .into_iter()
        .filter(|&store| scope.holds(store) && (store != Store::Table || before.foreign_table))
        .flat_map(Part::of)
        .copied()
        .collect();
    for part in Part::ALL.into_iter().filter(|part| !gone.contains(part)) {
        assert!(device.same_as(before, part), "{what}: {part:?} kept");
    }
    let health = StorageHealth::read_card(&mut device.card);
    for store in Store::ALL.into_iter().filter(|store| store.on_card()) {
        if Part::of(store).iter().any(|part| gone.contains(part)) {
            let health = health.of(store);
            assert!(
                health == Health::Current,
                "{what}: {} reads {health:?}",
                store.name()
            );
        }
    }
    for (store, region) in [
        (Store::Internal, Region::Data),
        (Store::Settings, Region::Configuration),
    ] {
        if scope.holds(store) {
            let bytes = device.flash.contents(region);
            assert!(
                bytes.iter().all(|b| *b == 0xff),
                "{what}: {region:?} erased"
            );
        }
    }
    if before.foreign_table {
        let terrain = &mut device.volume(&TERRAIN);
        let status = pack::status(terrain, &mut [0; 512]);
        assert_eq!(
            status,
            Ok(None),
            "{what}: the terrain pack went with the table"
        );
    }
}

/// Boot until the intent reads idle. A boot that offers the wipe again,
/// because the cut fell before the intent was recorded, starts it again.
fn boot_until_settled(device: &mut Device, start: Start, before: &Device, what: &str) {
    for _ in 0..4 {
        match device.boot() {
            Format::Idle | Format::Done => {
                if intent::at_boot(device.flash.reservations().intent()) == Found::Idle {
                    return;
                }
            }
            Format::Offered { .. } => {
                let kept = Part::ALL.iter().all(|&part| device.same_as(before, part));
                assert!(kept, "{what}: a cut before the intent changed nothing");
                let format = device.begin(start);
                assert!(
                    matches!(format, Format::Done | Format::Idle),
                    "{what}: {format:?}"
                );
            }
            other => panic!("{what}: boot ended {other:?}"),
        }
    }
    panic!("{what}: no boot settled the wipe");
}

/// The writes of `side` an uncut wipe from `image` makes, checking that it
/// finishes.
fn uncut_writes(image: &Device, start: Start, scope: Scope, side: Side) -> u64 {
    let mut uncut = image.clone();
    let begun = uncut.writes(side);
    let format = uncut.begin(start);
    assert!(matches!(format, Format::Done | Format::Idle), "{format:?}");
    let total = uncut.writes(side) - begun;
    uncut.power_on();
    boot_until_settled(&mut uncut, start, image, "uncut");
    assert_finished(&mut uncut, image, scope, false, "uncut");
    total
}

/// Cut at every write of `side` the wipe makes, then boot.
fn every_cut(image: &Device, start: Start, scope: Scope, side: Side, rng: &mut Rng) -> u64 {
    let total = uncut_writes(image, start, scope, side);
    for at in 0..total {
        let what = std::format!("{scope:?} {start:?} cut at {side:?} write {at} of {total}");
        let mut device = image.clone();
        device.cut_at(side, at, rng);
        device.begin(start);
        assert!(device.off(), "{what}: the cut fell inside the wipe");
        device.power_on();
        boot_until_settled(&mut device, start, image, &what);
        let unrecorded = matches!(side, Side::Flash) && at < INTENT_WRITES;
        assert_finished(&mut device, image, scope, unrecorded, &what);
    }
    total
}

fn every_cut_on_both_sides(foreign: &[Store], start: Start) {
    let image = Device::used(foreign);
    let scope = start.scope(foreign);
    let mut rng = Rng::new(u64::from(scope.bits()));
    for side in [Side::Card, Side::Flash] {
        every_cut(&image, start, scope, side, &mut rng);
    }
}

#[test]
fn a_wipe_of_one_store_cut_at_any_write_finishes_at_the_next_boot() {
    for store in Store::ALL {
        every_cut_on_both_sides(&[store], Start::ActOnOffer);
    }
}

#[test]
fn a_wipe_of_every_store_cut_at_any_write_finishes_at_the_next_boot() {
    every_cut_on_both_sides(&Store::ALL, Start::ActOnOffer);
}

#[test]
fn format_confirm_cut_at_any_write_finishes_at_the_next_boot() {
    every_cut_on_both_sides(&[], Start::FormatConfirm);
    every_cut_on_both_sides(&[Store::Settings], Start::FormatConfirm);
}

#[test]
fn a_clear_cut_at_any_write_and_again_while_it_resumes_still_finishes() {
    let mut image = Device::used(&[]);
    image.flash.region(Region::Data).fill(0);
    let scope = Start::Clear.scope(&[]);
    let mut rng = Rng::new(7);
    let total = every_cut(&image, Start::Clear, scope, Side::Flash, &mut rng);
    for first in 0..total {
        for second in 0.. {
            let what = std::format!("clear cut at {first} then {second}");
            let mut device = image.clone();
            device.cut_at(Side::Flash, first, &mut rng);
            device.begin(Start::Clear);
            device.power_on();
            device.cut_at(Side::Flash, second, &mut rng);
            device.boot();
            let cut_again = device.off();
            device.power_on();
            boot_until_settled(&mut device, Start::Clear, &image, &what);
            assert_finished(&mut device, &image, scope, first < INTENT_WRITES, &what);
            if !cut_again {
                break;
            }
        }
    }
}

#[test]
fn format_confirm_cut_on_the_card_finishes_the_boot_flash_stores_with_the_card_out() {
    let image = Device::used(&[Store::Settings]);
    let start = Start::FormatConfirm;
    let total = uncut_writes(&image, start, start.scope(&[]), Side::Card);
    let mut rng = Rng::new(3);
    for at in 0..total {
        let what = std::format!("card cut at {at} of {total}, then the card out");
        let mut device = image.clone();
        device.cut_at(Side::Card, at, &mut rng);
        device.begin(start);
        device.power_on();
        let card = device.card.written.clone();
        device.access = CardAccess::Out;
        assert!(matches!(device.boot(), Format::Done), "{what}");
        assert_eq!(device.card.written, card, "{what}: the card is left");
        for region in [Region::Data, Region::Configuration] {
            let bytes = device.flash.contents(region);
            assert!(
                bytes.iter().all(|b| *b == 0xff),
                "{what}: {region:?} erased"
            );
        }
        let found = intent::at_boot(device.flash.reservations().intent());
        assert_eq!(found, Found::Idle, "{what}");
    }
}
