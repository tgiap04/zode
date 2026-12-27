use std::{collections::BTreeMap, time::Duration};

use super::*;
use crate::WindowKind;

const NOW: i64 = 1_800_000_000;

fn series(points: &[ReadingPoint]) -> Series {
    Series {
        tag: "5h".into(),
        host: None,
        points: points.to_vec(),
    }
}

#[test]
fn a_point_is_added_when_the_percentage_or_the_reset_has_moved() {
    let last = ReadingPoint(NOW, 40, Some(NOW + 1000));
    for (next, added, why) in [
        (ReadingPoint(NOW + 9, 40, Some(NOW + 1000)), false, "same"),
        (ReadingPoint(NOW + 9, 41, Some(NOW + 1000)), true, "one up"),
        (
            ReadingPoint(NOW + 9, 39, Some(NOW + 1000)),
            true,
            "one down",
        ),
        (
            ReadingPoint(NOW + 9, 40, Some(NOW + 1059)),
            false,
            "59 s later",
        ),
        (
            ReadingPoint(NOW + 9, 40, Some(NOW + 1060)),
            true,
            "60 s later",
        ),
        (
            ReadingPoint(NOW + 9, 40, Some(NOW + 941)),
            false,
            "59 s earlier",
        ),
        (
            ReadingPoint(NOW + 9, 40, Some(NOW + 940)),
            true,
            "60 s earlier",
        ),
        (ReadingPoint(NOW + 9, 40, None), true, "reset gone"),
        (
            ReadingPoint(NOW - 1, 90, None),
            false,
            "older than the last",
        ),
    ] {
        let mut kept = series(&[last]);
        assert_eq!(kept.add(next), added, "{why}");
        assert_eq!(kept.points.len(), if added { 2 } else { 1 }, "{why}");
    }
    let mut empty = series(&[]);
    assert!(empty.add(last));
}

#[test]
fn a_second_value_in_one_second_replaces_the_first() {
    let mut kept = series(&[ReadingPoint(NOW, 40, None)]);
    assert!(kept.add(ReadingPoint(NOW, 44, None)));
    assert_eq!(kept.points, [ReadingPoint(NOW, 44, None)]);
}

#[test]
fn points_older_than_fourteen_days_or_from_too_far_ahead_are_dropped() {
    let oldest = NOW - 14 * 24 * 60 * 60;
    let mut all = BTreeMap::from([
        (
            "kept".to_string(),
            series(&[
                ReadingPoint(oldest - 1, 1, None),
                ReadingPoint(oldest, 2, None),
                ReadingPoint(NOW + 300, 3, None),
                ReadingPoint(NOW + 301, 4, None),
            ]),
        ),
        (
            "gone".to_string(),
            series(&[ReadingPoint(oldest - 1, 1, None)]),
        ),
    ]);
    prune(&mut all, NOW);
    assert_eq!(all.keys().collect::<Vec<_>>(), ["kept"]);
    assert_eq!(
        all["kept"].points,
        [
            ReadingPoint(oldest, 2, None),
            ReadingPoint(NOW + 300, 3, None)
        ]
    );
}

#[test]
fn a_series_of_401_points_is_thinned_to_400_keeping_both_ends() {
    let mut kept = series(&[]);
    for index in 0..401 {
        assert!(kept.add(ReadingPoint(NOW + index, (index % 2) as u8, None)));
    }
    assert_eq!(kept.points.len(), 400);
    assert_eq!(kept.points.first(), Some(&ReadingPoint(NOW, 0, None)));
    assert_eq!(kept.points.last(), Some(&ReadingPoint(NOW + 400, 0, None)));
    // The newest quarter is left as it was.
    assert!(
        kept.points[300..]
            .windows(2)
            .all(|pair| pair[1].0 - pair[0].0 == 1)
    );
}

#[test]
fn thinning_keeps_both_sides_of_a_reset() {
    let mut points: Vec<_> = (0..500)
        .map(|index| ReadingPoint(NOW + index * 10, if index == 100 { 0 } else { 90 }, None))
        .collect();
    thin(&mut points);
    assert!(points.len() <= MAX_POINTS);
    assert!(points.contains(&ReadingPoint(NOW + 990, 90, None)));
    assert!(points.contains(&ReadingPoint(NOW + 1000, 0, None)));
}

#[test]
fn the_129th_series_drops_the_one_read_longest_ago() {
    let mut all: BTreeMap<_, _> = (0..129)
        .map(|index| {
            // Named out of order, so that the name says nothing of the age.
            let age = (index * 37) % 129;
            (
                format!("{index:03}"),
                series(&[ReadingPoint(NOW - age, 1, None)]),
            )
        })
        .collect();
    let oldest = all
        .iter()
        .min_by_key(|(_, series)| series.points[0].0)
        .map(|(name, _)| name.clone())
        .unwrap();
    limit(&mut all);
    assert_eq!(all.len(), MAX_SERIES);
    assert!(!all.contains_key(&oldest));
}

#[test]
fn a_window_is_known_by_its_kind_and_its_model() {
    let window = |kind, label: Option<&'static str>| UsageWindow {
        percent: 1,
        resets_at: None,
        label: label.map(Into::into),
        kind,
        short_of_full: false,
    };
    let named = WindowKind::Named {
        tag: "pr",
        name: "Premium requests",
    };
    for (given, key, tag) in [
        (window(WindowKind::Session, None), "session", "5h"),
        (window(WindowKind::Weekly, None), "weekly", "wk"),
        (
            window(WindowKind::Weekly, Some("Fable")),
            "weekly/Fable",
            "wk Fable",
        ),
        (
            window(WindowKind::Span(Duration::from_secs(2_592_000)), None),
            "span-2592000",
            "30d",
        ),
        (window(named, None), "named-pr", "Premium requests"),
        (window(WindowKind::Unknown, Some("a|b")), "other/a_b", "a|b"),
        (window(WindowKind::Unknown, None), "other", "Window"),
    ] {
        assert_eq!(window_key(&given), key);
        assert_eq!(window_tag(&given), tag);
    }
}

/// A stretch without a reading counts as a day at most, however long it was.
#[test]
fn the_file_drops_what_has_fourteen_days_of_readings_after_it() {
    const DAY: i64 = 24 * 60 * 60;
    let kept_of = |times: Vec<i64>| {
        let points: Vec<_> = times.iter().map(|at| ReadingPoint(*at, 1, None)).collect();
        let mut all = BTreeMap::from([("one".to_string(), series(&points))]);
        age_out(&mut all);
        all.get("one").map_or(0, |series| series.points.len())
    };
    assert_eq!(kept_of((0..20).map(|day| NOW + day * DAY).collect()), 15);
    assert_eq!(kept_of(vec![NOW, NOW + 400 * DAY]), 2);
    assert_eq!(kept_of(Vec::new()), 0);
}

/// A clock that was wrong for one reading is no reason to keep fewer of the
/// others.
#[test]
fn one_reading_from_long_before_thins_the_others_no_more_than_a_day_would() {
    const QUARTER: i64 = 15 * 60;
    let kept_of = |first: Option<i64>| {
        let steady = (0..900).map(|index| ReadingPoint(NOW + index * QUARTER, 1, None));
        let mut points: Vec<_> = first
            .map(|at| ReadingPoint(at, 1, None))
            .into_iter()
            .chain(steady)
            .collect();
        thin(&mut points);
        points.iter().filter(|point| point.0 >= NOW).count()
    };
    let without = kept_of(None);
    let with = kept_of(Some(NOW - 365 * 24 * 60 * 60));
    assert!(with + without / 5 >= without, "{with} of {without}");
}

#[test]
fn the_name_of_a_window_is_stored_in_english() {
    let _language = i18n::set_language_for_test("vi");
    let unnamed = UsageWindow {
        percent: 1,
        resets_at: None,
        label: None,
        kind: WindowKind::Unknown,
        short_of_full: false,
    };
    assert_eq!(window_tag(&unnamed), "Window");
}
