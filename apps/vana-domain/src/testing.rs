//! Deterministic random input for host property tests.
//!
//! Property tests draw every case from a fixed seed, so a failure names the
//! case that reproduces it, and cap their cases so `cycling test` stays
//! quick. The generator is `firmware_services::testing::Rng`, shared by every
//! crate's property tests through that crate's `testing` feature.

use crate::ride::log::{Altitude, LapStart, Sample};
use device_api::bulk::{Error as MediaError, OwnedInfo, ReadWrite, SECTOR_SIZE};
use firmware_services::{files, volume};
use std::collections::BTreeMap;
use terrain::{Ahead, End};

pub use firmware_services::testing::Rng;
use std::vec::Vec;

pub const PRODUCT: crate::Product = crate::Product {
    name: "VANA C606",
    fit_id: 606,
};

/// Ride-shaped draws on the shared generator.
pub trait Draw {
    fn lap(&mut self) -> LapStart;
    fn sample(&mut self) -> Sample;
}

impl Draw for Rng {
    fn lap(&mut self) -> LapStart {
        self.pick(&[
            LapStart::Ride,
            LapStart::Manual,
            LapStart::Distance,
            LapStart::Step,
            LapStart::DistanceStep,
        ])
    }

    /// Any reading a sensor or the GPS can report, at any active time.
    fn sample(&mut self) -> Sample {
        Sample {
            active_ms: self.next(),
            utc_ms: self.option(|rng| rng.range(1_500_000_000_000, 2_500_000_000_000)),
            location_e7: self.option(|rng| {
                (
                    rng.range(0, 1_800_000_000) as i32 - 900_000_000,
                    (rng.range(0, 3_600_000_000) as i64 - 1_800_000_000) as i32,
                )
            }),
            heart_bpm: self.option(|rng| rng.next() as u16),
            cadence_tenths: self.option(|rng| rng.next() as u16),
            battery_percent: self.option(Self::byte),
            speed_mm_s: self.option(|rng| rng.next() as u32),
            power_watts: self.option(|rng| rng.next() as u16),
            gradient_tenths: self.option(|rng| rng.next() as i16),
            altitude: self.option(|rng| Altitude::from_dm(rng.next() as i32)),
            lap: self.one_in(4).then(|| self.lap()),
        }
    }
}

/// `check` run on `cases` cut into one part per host core, each part on
/// its own thread. The parts' results, in order.
pub fn across_cores<T: Sync, R: Send>(cases: &[T], check: impl Fn(&[T]) -> R + Sync) -> Vec<R> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let part = cases.len().div_ceil(cores).max(1);
    std::thread::scope(|scope| {
        let parts: Vec<_> = cases
            .chunks(part)
            .map(|part| scope.spawn(|| check(part)))
            .collect();
        parts.into_iter().map(|part| part.join().unwrap()).collect()
    })
}

/// How an interrupted sector erase leaves its sector. NOR erase only sets
/// bits, and one cut by power leaves cells across the whole sector partly
/// erased.
#[derive(Clone, Copy)]
pub struct EraseTear {
    pub progress: u16,
    pub seed: u64,
}

impl EraseTear {
    pub fn draw(rng: &mut Rng) -> Self {
        let progress = match rng.below(4) {
            0 => rng.pick(&[0, 1, 255, 256]),
            _ => rng.below(257) as u16,
        };
        Self {
            progress,
            seed: rng.next(),
        }
    }

    pub fn apply(self, stored: &mut [u8]) {
        let mut rng = Rng::new(self.seed);
        for byte in stored.iter_mut() {
            for bit in 0..8 {
                if rng.below(256) < u64::from(self.progress) {
                    *byte |= 1 << bit;
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct Cut {
    pub at: u64,
    pub seed: u64,
}

/// The two NOR sectors of a journal's region, `Region::Intent` unless
/// [`JournalFlash::of`] names another, with power cut at any mutation.
/// It models an interrupted NOR erase and program conservatively: a cut
/// erase leaves bits across the sector partly erased, a cut program leaves
/// its bytes partly programmed, and a cut commit word is marginal, so each
/// later read returns it whole or as it was left until a program completes
/// over it or the sector is erased.
pub struct JournalFlash {
    region: device_api::storage::Region,
    pub bytes: std::vec::Vec<u8>,
    pub mutations: u64,
    pub cut: Option<Cut>,
    pub off: bool,
    marginal: std::vec::Vec<(usize, u8)>,
    reads: Rng,
}

impl Default for JournalFlash {
    fn default() -> Self {
        Self {
            region: device_api::storage::Region::Intent,
            bytes: std::vec![0xff; 2 * 4096],
            mutations: 0,
            cut: None,
            off: false,
            marginal: std::vec::Vec::new(),
            reads: Rng::new(0),
        }
    }
}

impl JournalFlash {
    pub fn of(region: device_api::storage::Region) -> Self {
        Self {
            region,
            ..Self::default()
        }
    }

    pub fn power_on(&mut self, read_seed: u64) {
        self.off = false;
        self.cut = None;
        self.reads = Rng::new(read_seed);
    }

    fn mutation(&mut self) -> Result<Option<Rng>, ()> {
        if self.off {
            return Err(());
        }
        let at = self.mutations;
        self.mutations += 1;
        match self.cut {
            Some(cut) if cut.at == at => {
                self.off = true;
                Ok(Some(Rng::new(cut.seed)))
            }
            _ => Ok(None),
        }
    }
}

impl device_api::storage::OwnedFlash for JournalFlash {
    type Error = ();
    fn availability(
        &self,
        _region: device_api::storage::Region,
    ) -> device_api::observation::Availability {
        device_api::observation::Availability::Ready
    }
    fn geometry(&self, region: device_api::storage::Region) -> device_api::storage::Geometry {
        device_api::storage::Geometry {
            capacity: if region == self.region {
                self.bytes.len()
            } else {
                0
            },
            program_size: 4,
            erase_size: 4096,
            durable: true,
        }
    }
    fn read(
        &mut self,
        _: device_api::storage::Region,
        offset: usize,
        output: &mut [u8],
    ) -> Result<(), ()> {
        if self.off {
            return Err(());
        }
        output.copy_from_slice(&self.bytes[offset..offset + output.len()]);
        for &(at, whole) in &self.marginal {
            if let Some(byte) = at.checked_sub(offset).and_then(|i| output.get_mut(i))
                && self.reads.one_in(2)
            {
                *byte = whole;
            }
        }
        Ok(())
    }
    fn program(
        &mut self,
        _: device_api::storage::Region,
        offset: usize,
        bytes: &[u8],
    ) -> Result<(), ()> {
        let Some(mut tear) = self.mutation()? else {
            for (stored, new) in self.bytes[offset..].iter_mut().zip(bytes) {
                *stored &= new;
            }
            self.marginal
                .retain(|&(at, _)| !(offset..offset + bytes.len()).contains(&at));
            return Ok(());
        };
        let landed = tear.below(bytes.len() as u64 + 1) as usize;
        for (i, (stored, new)) in self.bytes[offset..].iter_mut().zip(bytes).enumerate() {
            let target = *stored & new;
            *stored &= match i.cmp(&landed) {
                core::cmp::Ordering::Less => *new,
                core::cmp::Ordering::Equal => new | tear.byte(),
                core::cmp::Ordering::Greater => 0xff,
            };
            if bytes.len() == 4 && *stored != target {
                self.marginal.push((offset + i, target));
            }
        }
        Err(())
    }
    fn erase(
        &mut self,
        _: device_api::storage::Region,
        offset: usize,
        length: usize,
    ) -> Result<(), ()> {
        let tear = self.mutation()?;
        self.marginal
            .retain(|&(at, _)| !(offset..offset + length).contains(&at));
        let Some(mut tear) = tear else {
            self.bytes[offset..offset + length].fill(0xff);
            return Ok(());
        };
        EraseTear {
            progress: tear.below(257) as u16,
            seed: tear.next(),
        }
        .apply(&mut self.bytes[offset..offset + length]);
        Err(())
    }
}

/// A rule every reached state keeps, by name.
pub type Holds<S> = (&'static str, fn(&S) -> bool);
/// A rule every transition keeps, by name: before, event, after.
pub type Legal<S, E> = (&'static str, fn(&S, E, &S) -> bool);

/// What a breadth-first search of every state reachable from `inits` found.
pub struct Report<E> {
    /// The frontier emptied within the budget; only then is the search
    /// exhaustive, up to a fingerprint collision.
    pub closed: bool,
    pub states: usize,
    /// Names of the states reached, each once, in the order first reached.
    pub reached: Vec<&'static str>,
    /// Each broken rule once, with the shortest event path that breaks it.
    pub broken: Vec<Broken<E>>,
}

pub struct Broken<E> {
    pub rule: &'static str,
    pub init_index: usize,
    pub path: Vec<E>,
}

#[derive(Clone, Copy)]
enum Step<E> {
    Init(usize),
    Edge { parent: usize, event: E },
}

/// Search breadth-first from `inits` through `next`, checking `holds` on
/// visited states and `legal` on every generated edge. Deduplication uses
/// 128-bit fingerprints from `S::hash`; callers must hash every distinction
/// relevant to state predicates or future behavior. Fingerprint collisions
/// can omit states. Discovering more than `budget` states truncates the search.
pub fn explore<S: Clone + core::hash::Hash, E: Copy>(
    inits: &[S],
    alphabet: impl Fn(&S) -> Vec<E>,
    next: impl Fn(&S, E) -> S,
    name: impl Fn(&S) -> &'static str,
    holds: &[Holds<S>],
    legal: &[Legal<S, E>],
    budget: usize,
) -> Report<E> {
    use std::collections::{HashSet, VecDeque};
    let names = holds
        .iter()
        .map(|(name, _)| name)
        .chain(legal.iter().map(|(name, _)| name));
    let unique: HashSet<_> = names.clone().collect();
    assert_eq!(unique.len(), names.count(), "rule names are unique");
    let mut trail: Vec<Step<E>> = Vec::new();
    let path = |trail: &[Step<E>], mut at: usize, last: Option<E>| {
        let mut path: Vec<E> = last.into_iter().collect();
        loop {
            match trail[at] {
                Step::Init(index) => {
                    path.reverse();
                    return (index, path);
                }
                Step::Edge { parent, event } => {
                    path.push(event);
                    at = parent;
                }
            }
        }
    };
    let mut report = Report {
        closed: false,
        states: 0,
        reached: Vec::new(),
        broken: Vec::new(),
    };
    let record = |report: &mut Report<E>, rule: &'static str, (init_index, path)| {
        if report.broken.iter().all(|broken| broken.rule != rule) {
            report.broken.push(Broken {
                rule,
                init_index,
                path,
            });
        }
    };
    let mut seen = HashSet::<u128, core::hash::BuildHasherDefault<Seen>>::default();
    let mut frontier = VecDeque::new();
    let mut admit = |state: S, from: Step<E>, trail: &mut Vec<Step<E>>, report: &mut Report<E>| {
        if !seen.insert(fingerprint(&state)) {
            return None;
        }
        let at = trail.len();
        trail.push(from);
        let named = name(&state);
        if !report.reached.contains(&named) {
            report.reached.push(named);
        }
        Some((at, state))
    };
    for (index, init) in inits.iter().enumerate() {
        if let Some(admitted) = admit(init.clone(), Step::Init(index), &mut trail, &mut report) {
            frontier.push_back(admitted);
        }
    }
    if trail.len() > budget {
        report.states = trail.len();
        return report;
    }
    while let Some((at, state)) = frontier.pop_front() {
        for (rule, keeps) in holds {
            if !keeps(&state) {
                record(&mut report, rule, path(&trail, at, None));
            }
        }
        for event in alphabet(&state) {
            let after = next(&state, event);
            for (rule, keeps) in legal {
                if !keeps(&state, event, &after) {
                    record(&mut report, rule, path(&trail, at, Some(event)));
                }
            }
            let from = Step::Edge { parent: at, event };
            if let Some(admitted) = admit(after, from, &mut trail, &mut report) {
                if trail.len() > budget {
                    report.states = trail.len();
                    return report;
                }
                frontier.push_back(admitted);
            }
        }
    }
    report.closed = true;
    report.states = trail.len();
    report
}

/// Two 64-bit folded-multiply lanes, as foldhash mixes, seeded and
/// multiplied apart. SipHash spent three quarters of a search hashing states.
struct Fingerprint([u64; 2]);

const LANES: [u64; 2] = [0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344];

fn folded(x: u64, k: u64) -> u64 {
    let product = u128::from(x) * u128::from(k);
    product as u64 ^ (product >> 64) as u64
}

impl Fingerprint {
    fn mix(&mut self, word: u64) {
        for (lane, k) in self.0.iter_mut().zip(LANES) {
            *lane = folded(*lane ^ word, k);
        }
    }
}

impl core::hash::Hasher for Fingerprint {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.mix(u64::from_le_bytes(word));
        }
        self.mix(bytes.len() as u64);
    }
    fn write_u8(&mut self, n: u8) {
        self.mix(n.into());
    }
    fn write_u16(&mut self, n: u16) {
        self.mix(n.into());
    }
    fn write_u32(&mut self, n: u32) {
        self.mix(n.into());
    }
    fn write_u64(&mut self, n: u64) {
        self.mix(n);
    }
    fn write_usize(&mut self, n: usize) {
        self.mix(n as u64);
    }
    fn finish(&self) -> u64 {
        self.0[0]
    }
}

fn fingerprint(state: &impl core::hash::Hash) -> u128 {
    let mut hasher = Fingerprint([0x0452_821e_638d_0137, 0xbe54_66cf_34e9_0c6c]);
    state.hash(&mut hasher);
    let [a, b] = hasher
        .0
        .map(|lane| folded(lane, 0x9e37_79b9_7f4a_7c15) ^ lane);
    u128::from(a) << 64 | u128::from(b)
}

/// The set of fingerprints seen: they are hashes already.
#[derive(Default)]
struct Seen(u64);

impl core::hash::Hasher for Seen {
    fn write(&mut self, _: &[u8]) {
        unreachable!("only u128 fingerprints are kept")
    }
    fn write_u128(&mut self, n: u128) {
        self.0 = n as u64;
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// A sparse owned region that starts blank.
#[derive(Clone, Default)]
pub struct Region(BTreeMap<u64, [u8; SECTOR_SIZE]>);

impl ReadWrite for Region {
    fn entropy(&mut self) -> u64 {
        0
    }
    fn owned_info(&mut self) -> Result<OwnedInfo, MediaError> {
        Ok(OwnedInfo {
            start_sector: 4096,
            sectors: 8_000_000,
            sector_size: SECTOR_SIZE as u16,
        })
    }
    fn owned_read(&mut self, index: u64, out: &mut [u8; SECTOR_SIZE]) -> Result<(), MediaError> {
        *out = self.0.get(&index).copied().unwrap_or([0; SECTOR_SIZE]);
        Ok(())
    }
    fn owned_write(&mut self, index: u64, input: &[u8; SECTOR_SIZE]) -> Result<(), MediaError> {
        self.0.insert(index, *input);
        Ok(())
    }
}

/// A region with a volume table and a formatted FILES volume.
pub fn formatted() -> Region {
    let mut region = Region::default();
    let mut sector = [0; SECTOR_SIZE];
    volume::create(&mut region, &mut sector).unwrap();
    let mut store = volume::open(&mut region, &volume::FILES, &mut sector).unwrap();
    files::format(&mut store, 7, &mut sector).unwrap();
    region
}

pub fn put(region: &mut Region, name: &str, bytes: &[u8]) {
    let mut sector = [0; SECTOR_SIZE];
    let mut store = volume::open(region, &volume::FILES, &mut sector).unwrap();
    let name = files::Name::new(name).unwrap();
    files::write(&mut store, &name, bytes, &mut sector).unwrap();
}

/// A look-ahead result with elevations from `road(metres)` in metres.
pub fn ahead(generation: u32, km: usize, road: impl Fn(f64) -> f64) -> Ahead {
    let mut ahead = Ahead {
        generation,
        confidence: 90,
        end: End::Horizon,
        ..Ahead::default()
    };
    ahead.len = km * 50 + 1;
    for index in 0..ahead.len {
        ahead.samples[index] = (road(index as f64 * 20.0) * 10.0).round() as i16;
    }
    ahead.matched = Some(terrain::Matched {
        tile: terrain::TileId {
            key: terrain::TileKey { row: 0, col: 0 },
            crc: 0,
            edges: 1,
        },
        edge: 0,
        segment: 0,
        fraction: 0.0,
        forward: Some(true),
        offset_m: 0.0,
        z_dm: 0,
        class: 3,
        flags: 0,
        confidence: 90,
        ridden_m: 0.0,
    });
    ahead
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(budget: usize) -> Report<u8> {
        explore(
            &[0u8],
            |_| std::vec![1, 2],
            |state, step| (state + step) % 10,
            |state| if state % 2 == 0 { "even" } else { "odd" },
            &[("below seven", |state| *state < 7)],
            &[("never wraps", |before, _, after| after > before)],
            budget,
        )
    }

    #[test]
    fn explore_reaches_every_state_and_names_the_shortest_path_to_each_broken_rule() {
        let report = count(100);
        assert!(report.closed);
        assert_eq!(report.states, 10);
        assert_eq!(report.reached, ["even", "odd"]);
        let path = |rule| {
            let broken = report
                .broken
                .iter()
                .find(|broken| broken.rule == rule)
                .unwrap();
            (broken.init_index, broken.path.clone())
        };
        assert_eq!(path("below seven"), (0, std::vec![1, 2, 2, 2]));
        assert_eq!(path("never wraps"), (0, std::vec![2, 2, 2, 2, 2]));
    }

    #[test]
    fn a_broken_rule_names_its_init_even_past_a_duplicate_init() {
        let report = explore(
            &[0u8, 0, 5],
            |_| std::vec::Vec::<u8>::new(),
            |state, _| *state,
            |_| "any",
            &[("not five", |state| *state != 5)],
            &[],
            100,
        );
        assert!(report.closed);
        assert_eq!(report.states, 2);
        assert_eq!(report.broken[0].init_index, 2);
        assert!(report.broken[0].path.is_empty());
    }

    #[test]
    fn explore_past_its_budget_is_not_closed() {
        let report = count(5);
        assert!(!report.closed);
        assert!(report.states > 5);
    }
}
