use super::*;
use vana_draw::theme::DARK;

fn text<const N: usize>(write: impl FnOnce(&mut Text<N>)) -> std::string::String {
    let mut out = Text::<N>::new();
    write(&mut out);
    out.as_str().into()
}

fn live(elapsed_ms: u64, along_m: u32, delta_ms: Option<i64>) -> Live {
    Live {
        elapsed_ms,
        along_m,
        to_go_m: 1000 - along_m,
        length_m: 1000,
        done_permille: (along_m * 1000 / 1000) as u16,
        delta_ms,
        grade_tenths: Some(61),
    }
}

fn shown(live: Option<Live>, pr_ms: Option<u32>) -> Shown {
    Shown {
        length_m: 1000,
        pr_ms,
        live,
        ..Shown::EMPTY
    }
}

#[test]
fn times_read_as_a_stopwatch() {
    assert_eq!(text::<12>(|out| clock(out, 0)), "0:00");
    assert_eq!(text::<12>(|out| clock(out, 252_400)), "4:12");
    assert_eq!(text::<12>(|out| clock(out, 3_725_000)), "1:02:05");
    assert_eq!(text::<12>(|out| signed(out, -8_400)), "-0:08");
    assert_eq!(text::<12>(|out| signed(out, 71_600)), "+1:12");
}

#[test]
fn distances_turn_to_kilometres_at_one() {
    assert_eq!(text::<12>(|out| distance(out, 850)), "850 m");
    assert_eq!(text::<12>(|out| distance(out, 1_249)), "1.2 km");
    assert_eq!(text::<12>(|out| distance(out, 12_960)), "13.0 km");
}

#[test]
fn the_verdict_says_ahead_behind_or_why_neither() {
    let verdict = |shown: Shown| {
        let mut out = Text::<24>::new();
        let tone = shown.verdict(&mut out);
        (std::string::String::from(out.as_str()), tone)
    };
    use theme::Tone;
    assert_eq!(
        verdict(shown(None, Some(180_000))),
        ("Starts at the line".into(), Tone::Sub)
    );
    assert_eq!(
        verdict(shown(Some(live(60_000, 300, None)), None)),
        ("No PR yet".into(), Tone::Sub)
    );
    assert_eq!(
        verdict(shown(Some(live(60_000, 300, Some(-8_000))), Some(1))),
        ("-0:08 ahead".into(), Tone::Good)
    );
    assert_eq!(
        verdict(shown(Some(live(60_000, 300, Some(12_000))), Some(1))),
        ("+0:12 behind".into(), Tone::Bad)
    );
    assert_eq!(
        verdict(shown(Some(live(60_000, 300, Some(-400))), Some(1))),
        ("Level with PR".into(), Tone::Text)
    );
}

#[test]
fn before_the_line_the_whole_length_is_to_go() {
    let armed = shown(None, Some(180_000));
    assert_eq!(text::<12>(|out| armed.to_go(out)), "1.0 km");
    assert_eq!(text::<12>(|out| armed.elapsed(out)), "0:00");
    assert_eq!(text::<16>(|out| armed.progress(out)), "0.0/1.0 km");
    let riding = shown(Some(live(95_000, 420, None)), None);
    assert_eq!(text::<12>(|out| riding.to_go(out)), "580 m");
    assert_eq!(text::<12>(|out| riding.elapsed(out)), "1:35");
    assert_eq!(text::<12>(|out| riding.pr(out)), "None");
    assert_eq!(text::<12>(|out| riding.grade(out)), "6.1%");
    assert_eq!(text::<16>(|out| riding.progress(out)), "0.4/1.0 km");
}

#[test]
fn a_finish_leaves_a_new_pr_or_its_gap_or_its_speed() {
    let toast = |note: Note| {
        let toast = note.toast();
        (
            std::string::String::from_utf8(toast.text().to_vec()).unwrap(),
            std::string::String::from_utf8(toast.detail().unwrap_or(&[]).to_vec()).unwrap(),
        )
    };
    let faster = Note {
        elapsed_ms: 252_000,
        pr_ms: Some(260_000),
        delta_ms: Some(-8_000),
        distance_m: 1_000,
    };
    assert!(faster.new_pr());
    assert_eq!(
        toast(faster),
        ("NEW PR 4:12".into(), "PR 4:20 · -0:08".into())
    );
    let slower = Note {
        delta_ms: Some(12_000),
        ..faster
    };
    assert!(!slower.new_pr());
    assert_eq!(
        toast(slower),
        ("SEGMENT 4:12".into(), "PR 4:20 · +0:12".into())
    );
    let first = Note {
        elapsed_ms: 150_000,
        pr_ms: None,
        delta_ms: None,
        distance_m: 1_000,
    };
    assert_eq!(
        toast(first),
        ("SEGMENT 2:30".into(), "1.0 KM · 24.0 KM/H".into())
    );
}

fn climb(points: usize, rise_dm: i32) -> std::vec::Vec<Placed> {
    (0..points)
        .map(|at| Placed {
            east: at as f32 * 10.0,
            north: 0.0,
            along: at as f32 * 10.0,
            ele_dm: rise_dm * at as i32 / (points as i32 - 1),
        })
        .collect()
}

fn rect() -> Rect {
    Rect {
        left: 20,
        top: 200,
        right: 220,
        bottom: 260,
    }
}

#[test]
fn a_climb_rises_left_to_right_and_greys_what_is_ridden() {
    let path = climb(21, 400);
    let mut profile = Profile::EMPTY;
    profile.lay(&path, 100.0, rect());
    assert!(!profile.is_empty());
    assert_eq!(profile.rows(), 200..260);
    let top = |x: f32| profile.top_at(x);
    assert!(top(25.0) > top(120.0) && top(120.0) > top(215.0));
    assert!(
        top(215.0) >= 200.0 + HEADROOM - 1.0,
        "keeps room for the rider"
    );
    let bg = chrome::Shown(DARK.bg);
    // Ground near the bottom: ridden grey on the left, a grade's fill ahead.
    let ridden = profile.pixel(&DARK, 22, 258, bg).unwrap();
    assert_eq!(ridden, chrome::Shown(DARK.off));
    let ahead = profile.pixel(&DARK, 210, 258, bg).unwrap();
    assert_eq!(ahead, chrome::Shown(DARK.steep(200).0));
    // Above the ground nothing, outside the box nothing.
    assert_eq!(profile.pixel(&DARK, 210, 201, bg), None);
    assert_eq!(profile.pixel(&DARK, 10, 258, bg), None);
    // The rider's dot sits on the ground halfway along.
    let (x, y) = profile.rider.unwrap();
    assert_eq!(x, 20 + (0.5 * 199.0) as i16);
    assert_eq!(
        profile.pixel(&DARK, x as usize, y as usize, bg),
        Some(chrome::Shown(DARK.text))
    );
}

#[test]
fn a_flat_or_unknown_profile_lies_flat() {
    let mut path = climb(11, 400);
    path[3].ele_dm = NO_ELEVATION;
    let mut profile = Profile::EMPTY;
    profile.lay(&path, 0.0, rect());
    assert!(!profile.is_empty());
    assert_eq!(profile.top_at(25.0), profile.top_at(215.0));
    let mut level = Profile::EMPTY;
    level.lay(&climb(11, 20), 0.0, rect());
    let rise = level.top_at(25.0) - level.top_at(215.0);
    assert!(rise < 10.0, "two metres stay small: {rise}");
}

#[test]
fn no_path_or_no_room_paints_nothing() {
    let mut profile = Profile::EMPTY;
    profile.lay(&[], 0.0, rect());
    assert!(profile.is_empty());
    profile.lay(
        &climb(5, 100),
        0.0,
        Rect {
            bottom: 205,
            ..rect()
        },
    );
    assert!(profile.is_empty());
    assert_eq!(profile.pixel(&DARK, 100, 202, chrome::Shown(0)), None);
}
