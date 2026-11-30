use super::*;

/// Distances of four to seven figures, each in its widest and narrowest
/// digits, then the shortest of each width.
fn distances_of_four_to_seven_figures() -> std::vec::Vec<u64> {
    let mut mm = std::vec::Vec::new();
    for figures in 4..=7u32 {
        let first = 10u64.pow(figures - 1);
        let same = |digit: u64| digit * (10u64.pow(figures) - 1) / 9;
        let numbers = (1..=9).map(same).chain([first]);
        for number in numbers {
            mm.push(number * 100_000);
            if figures == 4 {
                mm.push(number * 10_000);
            }
        }
    }
    mm
}

/// Every reach from 150 m to 1 km and every distance shown get the scale
/// label that fits beside the distance, or none.
#[test]
fn the_scale_label_shows_whole_beside_every_distance_at_every_reach() {
    use crate::screens::chrome::layout::text;
    use firmware_shell::rendering::font::SPILL;
    const ROUND: [(f32, &str); 3] = [(250.0, "250 M"), (100.0, "100 M"), (50.0, "50 M")];
    const AHEAD_M: core::ops::RangeInclusive<u16> = 150..=1_000;
    let ride = track_crumbs(&[(0.0, 0.0), (0.0, 800.0)]);
    let distances = distances_of_four_to_seven_figures();
    let mut drawn_pairs = 0;
    for device in crate::screens::panels::ALL {
        let (foot, at) = (laid(device).foot, &device.scaled);
        let (caption, figures) = (at.face(FaceRole::Caption), at.face(FaceRole::Foot20));
        let shown = |mm: u64| {
            let mut shown = Text::<12>::new();
            kilometres(&mut shown, mm);
            shown
        };
        let want = |ahead_m: u16, mm: u64| {
            let reach = Reach::new(ahead_m, super::roads::Detail::Streets);
            let per_m = Pose::new(reach, &laid(device).free, 0).px_per_m();
            let distance_left = foot.distance_right - figures.width(shown(mm).as_bytes());
            ROUND.iter().find_map(|&(m, label)| {
                let bar = libm::roundf(m * per_m) as usize;
                let label_right = foot.bar.left + bar + foot.gap + caption.width(label.as_bytes());
                (bar <= foot.bar.width() && label_right + SPILL + foot.gap <= distance_left)
                    .then_some((bar, label))
            })
        };
        let label = |ahead_m: u16, mm: u64| want(ahead_m, mm).map(|(_, label)| label);
        for ahead_m in AHEAD_M {
            let edges: std::vec::Vec<u64> = distances
                .iter()
                .copied()
                .filter(|&mm| {
                    let near = [ahead_m.saturating_sub(1), ahead_m + 1];
                    !AHEAD_M.contains(&near[0])
                        || !AHEAD_M.contains(&near[1])
                        || near.iter().any(|&m| label(m, mm) != label(ahead_m, mm))
                })
                .collect();
            if edges.is_empty() {
                continue;
            }
            let reach = Reach::new(ahead_m, super::roads::Detail::Streets);
            let mut frame = std::boxed::Box::new(Frame::default());
            let mut cache = Cache::new(&mut frame);
            cache.update_on(
                &Track {
                    reach,
                    ..free(&ride)
                },
                device,
            );
            for mm in edges {
                drawn_pairs += 1;
                let mut view = View::new(Page::Ride, 0, None);
                view.device = device;
                view.ride_page = RidePage::Map;
                view.show_map(cache.filled());
                view.totals.add(1000, mm, &Default::default(), None);
                view.compose_main();
                view.prepare();
                let shown = shown(mm);
                let what = std::format!("{:?} {ahead_m} m ahead, {} km", at.panel, shown.as_str());
                let canvas = view.canvas();
                let texts: std::vec::Vec<_> = canvas
                    .runs
                    .iter()
                    .filter_map(text)
                    .filter(|(_, rect)| rect.top >= foot.rect.top)
                    .collect();
                let distance = texts.iter().find(|(name, _)| name == shown.as_str());
                let distance = distance.unwrap_or_else(|| panic!("{what}: {texts:?}")).1;
                let label = texts
                    .iter()
                    .find(|(name, rect)| name != "KM" && rect.right <= distance.left);
                let bar = canvas
                    .shapes
                    .iter()
                    .map(crate::screens::canvas::Shape::bounds)
                    .find(|rect| rect.top == foot.bar.top && rect.left == foot.bar.left)
                    .map(|rect| rect.width());
                let drawn = label.map(|(name, rect)| (bar, name.as_str(), rect.right));
                match want(ahead_m, mm) {
                    Some((want, name)) => {
                        let (bar, label, right) =
                            drawn.unwrap_or_else(|| panic!("{what}: {name} fits, none drawn"));
                        assert_eq!((bar, label), (Some(want), name), "{what}");
                        assert!(
                            right + foot.gap <= distance.left,
                            "{what}: {label} meets it"
                        );
                    }
                    None => assert_eq!((bar, drawn), (None, None), "{what}: none fits"),
                }
            }
        }
    }
    std::println!("{drawn_pairs} reaches and distances drawn");
}
