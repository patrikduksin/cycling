use super::format::{Goes, Shows};
use super::home::{Home, Strip};
use super::phone::Shown;
use super::power::Sheet;
use super::ride::{ClimbLent, RidePage};
use super::rides::At;
use super::segment::samples as segment_samples;
use super::sensors::Menu;
use super::workout::{Page, View};
use crate::clock::Local;
use crate::compose::builtin::{Laids, ScreenId};
use std::string::String;
use std::vec::Vec;
use vana_domain::ride::climb::Summary;
use vana_domain::ride::log::Status;
use vana_draw::chrome::{Battery, Gps, Row, Toast, Tone};
use vana_draw::panels::ALL;
use vana_draw::{Device, look};

type Fill = fn(&mut View<'static>);

const MORNING: Local = Local(9 * 3600 + 41 * 60);

const PAGES: &[(&str, &str, Fill)] = &[
    ("brand", "reveal", |v| {
        v.page = Page::Boot;
        v.reveal = vana_draw::brand::DONE / 2;
    }),
    ("brand", "boot", |v| {
        v.page = Page::Boot;
        v.reveal = vana_draw::brand::DONE;
    }),
    ("home", "no-sensors", |v| home(v)),
    ("home", "toast", |v| {
        home(v);
        v.toast = Some(Toast::new("RIDE SAVED", Tone::Good));
    }),
    ("home", "low-battery", |v| {
        home(v);
        v.battery = Some(Battery {
            percent: 12,
            charging: false,
            phase: 0,
        });
    }),
    ("sensors", "list", |v| {
        v.page = Page::Sensors;
        v.show_sensors(leak(Menu::default()));
    }),
    ("ride-main", "ready", |v| {
        ride(v, RidePage::Main, Status::Ready)
    }),
    ("ride-main", "free-ride", |v| {
        ride(v, RidePage::Main, Status::Recording);
    }),
    ("ride-main", "radar", |v| {
        ride(v, RidePage::Main, Status::Recording);
        v.radar_paired = true;
    }),
    ("ride-main", "toast", |v| {
        ride(v, RidePage::Main, Status::Recording);
        v.toast = Some(Toast::new("LAP 2 10:04", Tone::Info));
    }),
    ("ride-main", "no-readings", |v| {
        ride(v, RidePage::Main, Status::Recording);
        v.sample = Default::default();
        v.power_3s = None;
        v.gps = Gps::Searching;
    }),
    ("ride-climb", "flat", |v| {
        ride(v, RidePage::Climb, Status::Recording);
        v.show_climb(ClimbLent::NONE);
    }),
    ("ride-climb", "climbing", |v| {
        ride(v, RidePage::Climb, Status::Recording);
        v.show_climb(ClimbLent {
            climbing: Some(Summary {
                start_mm: 1_000_000,
                start_altitude_dm: 6_000,
                gain_dm: 420,
                length_mm: 700_000,
                time_ms: 180_000,
                steepest_tenths: Some(81),
            }),
            ..ClimbLent::NONE
        });
    }),
    ("ride-workout", "ftp-twenty", |v| {
        ride(v, RidePage::Workout, Status::Recording);
        let player = leak(vana_domain::workout::player::Player::new(
            vana_domain::workout::fixtures::FTP_TWENTY,
        ));
        v.training = Some(super::ride::Training::of(player, &v.profile));
        v.compose_main();
        let laid = v.composed().expect("the workout page has a tree");
        let rect = crate::compose::kit::chart::plotted(
            laid.box_of(crate::compose::registry::CHART)
                .expect("a chart"),
            &v.device.scaled,
        );
        let theme = crate::compose::data::Data::theme(&*v);
        v.show_workout(super::ride::workout_chart(player, &v.profile, rect, theme));
    }),
    ("ride-map", "no-track", |v| {
        ride(v, RidePage::Map, Status::Recording);
        v.show_map(None);
    }),
    ("paused", "free-ride", |v| {
        ride(v, RidePage::Main, Status::Paused);
        v.pause_screen = true;
        v.paused_secs = 95;
    }),
    ("paused", "auto", |v| {
        ride(v, RidePage::Main, Status::Paused);
        v.auto_paused = true;
        v.pause_screen = true;
    }),
    ("end-ride", "free-ride", |v| {
        ride(v, RidePage::Main, Status::Paused);
        v.page = Page::EndRide;
    }),
    ("ride-done", "distance", |v| {
        v.page = Page::Done;
        v.state = Status::Saved;
        v.show_done(leak(super::done::Done::new(
            None,
            &[],
            &Default::default(),
            &Default::default(),
        )));
    }),
    ("lose-rides", "unsaved", |v| {
        v.page = Page::LoseRides;
        v.unsaved = 3;
    }),
    ("format", "wait", |v| v.page = Page::Format),
    ("phone", "window", |v| phone(v, Shown::Window)),
    ("phone", "foreign", |v| phone(v, Shown::Foreign)),
    ("phone", "digits", |v| phone(v, Shown::Digits(482_913))),
    ("phone", "paired-tick", |v| phone(v, Shown::Tick)),
    ("phone", "paired", |v| {
        phone(v, Shown::Paired { connected: false });
    }),
    ("phone", "connected", |v| {
        phone(v, Shown::Paired { connected: true });
    }),
    ("phone", "forget", |v| phone(v, Shown::Forget)),
    ("profile", "unset", |v| profile(v, None)),
    ("profile", "editing-ftp", |v| {
        v.rider = vana_domain::ride::rider::Rider::decode([72, 41, 0]).unwrap_or_default();
        profile(v, Some(super::profile::Field::Ftp));
    }),
    ("rides", "empty", |v| rides(v, At::List, 0)),
    ("rides", "list", |v| rides(v, At::List, 9)),
    ("rides", "ride", |v| rides(v, At::Ride, 9)),
    ("rides", "unsaved", |v| rides(v, At::Ride, 1)),
    ("rides", "delete", |v| rides(v, At::Asking, 9)),
    ("routes", "empty", |v| routes(v, super::routes::At::List, 0)),
    ("routes", "three", |v| routes(v, super::routes::At::List, 3)),
    ("routes", "full", |v| routes(v, super::routes::At::List, 5)),
    ("routes", "route", |v| {
        routes(v, super::routes::At::Route, 3)
    }),
    ("segment-offer", "offer", |v| {
        ride(v, RidePage::Main, Status::Recording);
        v.show_segment(leak(segment_samples::offer()));
    }),
    ("ride-segment", "ahead", |v| {
        ride_segment(v, Some(-8_400), false)
    }),
    ("ride-segment", "behind", |v| {
        ride_segment(v, Some(12_300), false)
    }),
    ("ride-segment", "no-pr", |v| ride_segment(v, None, false)),
    ("ride-segment", "armed", |v| ride_segment(v, None, true)),
    ("ride-segment", "radar", |v| {
        v.radar_paired = true;
        ride_segment(v, Some(-8_400), false);
    }),
    ("ride-main", "segment-pr", |v| {
        ride(v, RidePage::Main, Status::Recording);
        let note = super::segment::Note {
            elapsed_ms: 252_000,
            pr_ms: Some(260_000),
            delta_ms: Some(-8_000),
            distance_m: 1_200,
        };
        v.toast = Some(note.toast());
    }),
];

/// The segment page on OLD LA HONDA, `delta_ms` against its PR (none
/// without one), or before its start line when `armed`.
fn ride_segment(view: &mut View<'static>, delta_ms: Option<i64>, armed: bool) {
    ride(view, RidePage::Segment, Status::Recording);
    let mut shown = segment_samples::shown(delta_ms, false);
    if delta_ms.is_none() {
        shown.pr_ms = None;
    }
    if armed {
        shown.pr_ms = Some(260_000);
        shown.live = None;
    }
    view.show_segment(leak(shown));
    view.compose_main();
    let rect = view
        .composed()
        .and_then(|laid| laid.box_of(crate::compose::registry::SEGMENT_PROFILE));
    if let Some(rect) = rect {
        let along = shown.live.map_or(0.0, |live| live.along_m as f32);
        shown.profile.lay(&segment_samples::path(), along, rect);
    }
    view.show_segment(leak(shown));
}

/// The ROUTES page at `at` over `count` routes, the second loaded and
/// opened, its outline a loop north-east of a rider 2 km away.
fn routes(view: &mut View<'static>, at: super::routes::At, count: usize) {
    use super::routes::{Facts, Outline, Shown, Start, Tag};
    use vana_domain::ride::course::Point;
    let route = |n: usize| {
        let mut facts = Facts::EMPTY;
        facts.distance_m = 42_100 + n as u32 * 7_300;
        facts.ascent_m = 512 - n as u32 * 90;
        facts.tag = [Tag::Gpx, Tag::Strava, Tag::Segment][n % 3];
        facts.active = n == 1;
        facts.set_name(["Morning loop", "Col de la Croix-de-Fer", "Lakeside"][n % 3]);
        facts
    };
    let points: std::vec::Vec<Point> = (0..24)
        .filter_map(|n| {
            let turn = n as f32 / 24.0 * core::f32::consts::TAU;
            Point::new(
                476_000_000 + (libm::sinf(turn) * 150_000.0) as i32,
                85_000_000 + (libm::cosf(turn) * 250_000.0) as i32,
            )
        })
        .collect();
    let shown = |outline| Shown {
        at,
        rows: (0..count).map(route).collect(),
        focus: 1.min(count.saturating_sub(1)),
        route: route(1),
        start: Start::Away {
            metres: 2_300,
            towards: "NE",
        },
        outline,
    };
    view.page = Page::Routes;
    view.show_routes(leak(shown(Outline::EMPTY)));
    view.compose_main();
    let rect = view
        .composed()
        .and_then(|laid| laid.box_of(crate::compose::registry::ROUTE_MAP));
    let mut outline = Outline::EMPTY;
    if let Some(rect) = rect {
        outline.lay(&points, Some((475_900_000, 84_800_000)), rect);
    }
    view.show_routes(leak(shown(outline)));
}

/// The RIDES page at `at` over `count` rides, the second focused; a single
/// ride is one the phone has not confirmed.
fn rides(view: &mut View<'static>, at: At, count: usize) {
    use super::rides::{Facts, ROWS, Shown};
    let ride = |n: usize| Facts {
        start: Some(1_797_292_800 + 9 * 3600 - n as u64 * 86_400),
        active_s: 3_723 + n as u32 * 600,
        distance_m: Some(24_300 + n as u32 * 1_000),
        ascent_m: n.is_multiple_of(2).then_some(312),
        avg_power: Some(201),
        normalized_power: Some(214),
        avg_heart_bpm: (!n.is_multiple_of(3)).then_some(141),
        unsaved: count == 1,
    };
    let focus = 1.min(count.saturating_sub(1));
    view.page = Page::Rides;
    view.show_rides(leak(Shown {
        at,
        rows: (0..count.min(ROWS)).map(ride).collect(),
        first: 0,
        focus,
        count,
        reading: false,
        ride: ride(focus),
    }));
}

const GOES: &[(&str, Goes)] = &[
    ("rides-and-settings", Goes::RidesAndSettings),
    ("whole-card", Goes::WholeCard),
    ("card-rides", Goes::CardRides),
    ("card-files", Goes::CardFiles),
    ("traces", Goes::Traces),
    ("ride-log", Goes::RideLog),
    ("foreign-settings", Goes::Settings),
    ("rides-and-more", Goes::RidesAndMore),
];

const SHEETS: &[(&str, Sheet)] = &[
    ("turn-off", Sheet::Confirm { unsaved: 0 }),
    ("sync-first", Sheet::Confirm { unsaved: 2 }),
    ("auto-off", Sheet::Warning { seconds: 30 }),
    ("turning-off", Sheet::TurningOff { progress: 500 }),
    (
        "charging",
        Sheet::Charging {
            battery: Battery {
                percent: 64,
                charging: true,
                phase: 1,
            },
            known: true,
        },
    ),
];

fn leak<T>(value: T) -> &'static T {
    std::boxed::Box::leak(std::boxed::Box::new(value))
}

fn home(view: &mut View<'static>) {
    view.page = Page::Home;
    view.set_home(Home {
        local: Some(MORNING),
        sensors: heapless::Vec::new(),
        today: None,
        strip: Strip::default(),
    });
}

fn ride(view: &mut View<'static>, page: RidePage, state: Status) {
    view.page = Page::Ride;
    view.ride_page = page;
    view.state = state;
    view.active_secs = 47 * 60 + 12;
    view.gps = Gps::Fixed;
    view.power_3s = Some(232);
    view.sample.speed_mm_s = Some(8_333);
    view.sample.power_watts = Some(232);
    view.sample.heart_bpm = Some(142);
    view.sample.cadence_tenths = Some(880);
    view.sample.gradient_tenths = Some(32);
}

fn phone(view: &mut View<'static>, shown: Shown) {
    view.page = Page::Phone;
    view.show_phone(shown);
}

fn profile(view: &mut View<'static>, editing: Option<super::profile::Field>) {
    view.page = Page::Profile;
    view.show_profile(editing, crate::screens::sheet::PhoneRow::Paired);
}

fn fresh(device: &'static Device, light: bool) -> View<'static> {
    let mut view = View::new(Page::Home, 0, Some(MORNING));
    view.device = device;
    view.light = light;
    view.battery = Some(Battery {
        percent: 64,
        charging: false,
        phase: 0,
    });
    view
}

struct Painted {
    width: usize,
    height: usize,
    below_bar: usize,
    pixels: Vec<u16>,
}

impl Painted {
    fn blank(device: &'static Device) -> Self {
        let panel = device.scaled.panel;
        Self {
            width: panel.width,
            height: panel.height,
            below_bar: vana_draw::chrome::status_bar(&device.scaled).bottom,
            pixels: std::vec![0; panel.width * panel.height],
        }
    }

    fn rows(&mut self) -> impl Iterator<Item = (usize, &mut [u16])> {
        self.pixels.chunks_mut(self.width).enumerate()
    }
}

struct Cell {
    id: ScreenId,
    screen: &'static str,
    variant: String,
    painted: Painted,
}

fn paint_view(mut view: View<'static>) -> (ScreenId, Painted) {
    view.compose_main();
    let id = view.screen_id();
    assert!(view.composed().is_some(), "{id:?} has no tree");
    let mut painted = Painted::blank(view.device);
    let scene = view.prepare();
    scene.check_layout();
    for (y, row) in painted.rows() {
        firmware_shell::shell::Picture::paint(&scene, &mut Row::new(y, row));
    }
    (id, painted)
}

fn paint_sheet(device: &'static Device, light: bool, sheet: Sheet) -> (ScreenId, Painted) {
    let built_in = crate::compose::Screens::EMPTY;
    let mut laids = Laids::new(device, Default::default(), &built_in);
    laids.show(sheet.screen(), device, &built_in);
    let laid = laids
        .get(sheet.screen())
        .expect("the sheet's screen has a tree");
    let (canvas, cues) = (sheet.canvas(laid), Sheet::cues(laid));
    Sheet::check_layout(&canvas, device);
    let mut painted = Painted::blank(device);
    for (y, row) in painted.rows() {
        let mut row = Row::new(y, row);
        Sheet::paint(&canvas, &cues, device, &mut row.looked(look::look(light)));
    }
    (sheet.screen(), painted)
}

fn cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    for &device in &ALL {
        for light in [false, true] {
            let look = if light { "-light" } else { "" };
            let mut push = |screen, variant: &str, (id, painted)| {
                cells.push(Cell {
                    id,
                    screen,
                    variant: std::format!("{variant}{look}"),
                    painted,
                });
            };
            for &(screen, variant, fill) in PAGES {
                let mut view = fresh(device, light);
                fill(&mut view);
                push(screen, variant, paint_view(view));
            }
            for &(variant, goes) in GOES {
                let mut view = fresh(device, light);
                view.page = Page::Format;
                view.format = Shows::Question(goes);
                push("format", variant, paint_view(view));
            }
            for &(variant, sheet) in SHEETS {
                push("power", variant, paint_sheet(device, light, sheet));
            }
        }
    }
    cells
}

fn hash(pixels: &[u16]) -> u64 {
    pixels.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &pixel| {
        (hash ^ u64::from(pixel)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[test]
fn every_screen_paints_in_each_variant_on_each_panel_and_look() {
    let started = std::time::Instant::now();
    let cells = cells();
    let elapsed = started.elapsed();
    let drawn = |id: &ScreenId| cells.iter().any(|cell| cell.id == *id);
    let undrawn = |id: &ScreenId| UNDRAWN.iter().any(|(undrawn, _)| undrawn == id);
    let missing: Vec<_> = (ScreenId::ALL.iter())
        .filter(|id| !drawn(id) && !undrawn(id))
        .collect();
    assert!(missing.is_empty(), "no gallery cell draws {missing:?}");
    let drawn_now: Vec<_> = UNDRAWN.iter().filter(|(id, _)| drawn(id)).collect();
    assert!(
        drawn_now.is_empty(),
        "{drawn_now:?} are drawn: strike them from UNDRAWN"
    );
    for cell in &cells {
        let Painted {
            width,
            height,
            below_bar,
            pixels,
        } = &cell.painted;
        let body = &pixels[below_bar * width..];
        assert!(
            body.iter().any(|&pixel| pixel != body[0]),
            "{}/{}@{width}x{height} is one flat colour below the status bar",
            cell.screen,
            cell.variant,
        );
    }
    std::println!("{} cells in {elapsed:?}", cells.len());
    if let Some(dir) = std::env::var_os("SCREENS_OUT") {
        write(std::path::Path::new(&dir), &cells);
    }
}

const UNDRAWN: &[(ScreenId, &str)] = &[
    (
        ScreenId::SensorDetail,
        "needs a saved sensor the menu opened",
    ),
    (
        ScreenId::PowerMeter,
        "needs a saved power meter the menu opened",
    ),
    (
        ScreenId::ForgetSensor,
        "needs a saved sensor the menu opened",
    ),
    (
        ScreenId::SensorsNearby,
        "needs sensors the menu found nearby",
    ),
    (ScreenId::ControlSheet, "needs the pulled sheet's facts"),
    (ScreenId::HomeToday, "needs a workout planned for today"),
];

fn write(dir: &std::path::Path, cells: &[Cell]) {
    let mut index = String::new();
    for cell in cells {
        let painted = &cell.painted;
        let name = std::format!("{}@{}x{}", cell.variant, painted.width, painted.height);
        let folder = dir.join(cell.screen);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(std::format!("{name}.png")), png(painted)).unwrap();
        index += &std::format!("{}/{name}\t{:016x}\n", cell.screen, hash(&painted.pixels));
    }
    std::fs::write(dir.join("index.tsv"), index).unwrap();
}

fn png(cell: &Painted) -> Vec<u8> {
    let mut raw = Vec::with_capacity(cell.height * (1 + cell.width * 3));
    for row in cell.pixels.chunks(cell.width) {
        raw.push(0);
        for &pixel in row {
            let (r, g, b) = (pixel >> 11, (pixel >> 5) & 0x3f, pixel & 0x1f);
            raw.extend([
                (r << 3 | r >> 2) as u8,
                (g << 2 | g >> 4) as u8,
                (b << 3 | b >> 2) as u8,
            ]);
        }
    }
    let zlib = stored_zlib(&raw);
    let mut header = Vec::new();
    header.extend((cell.width as u32).to_be_bytes());
    header.extend((cell.height as u32).to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    let mut out = std::vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    for (kind, data) in [(b"IHDR", header), (b"IDAT", zlib), (b"IEND", Vec::new())] {
        out.extend((data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend(kind);
        out.extend(&data);
        out.extend(crc32(&out[start..]).to_be_bytes());
    }
    out
}

fn stored_zlib(raw: &[u8]) -> Vec<u8> {
    let mut zlib = std::vec![0x78, 0x01];
    let blocks = raw.chunks(0xffff);
    let count = blocks.len();
    for (i, block) in blocks.enumerate() {
        let len = block.len() as u16;
        zlib.push(u8::from(i + 1 == count));
        zlib.extend(len.to_le_bytes());
        zlib.extend((!len).to_le_bytes());
        zlib.extend(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend((b << 16 | a).to_be_bytes());
    zlib
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}
