use chrono::{DateTime, TimeDelta, Utc};

use super::*;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

fn at(milliseconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(1_800_000_000_000 + milliseconds).expect("a representable time")
}

#[test]
fn a_countdown_floors_to_two_units_and_says_now_once_it_is_over() {
    for (left, expected) in [
        (-MINUTE, "now"),
        (0, "now"),
        (59_000, "0m"),
        (MINUTE, "1m"),
        (59 * MINUTE + 59_000, "59m"),
        (HOUR, "1h"),
        (3 * HOUR + 54 * MINUTE, "3h 54m"),
        (23 * HOUR + 59 * MINUTE, "23h 59m"),
        (DAY, "1d"),
        (6 * DAY, "6d"),
        (6 * DAY + 7 * HOUR + 40 * MINUTE, "6d 7h"),
    ] {
        assert_eq!(
            countdown(TimeDelta::milliseconds(left)),
            expected,
            "{left} ms"
        );
    }
}

#[test]
fn a_window_without_a_reset_is_named_by_its_length() {
    for (minutes, expected) in [
        (10_080, "wk"),
        (300, "5h"),
        (60, "1h"),
        (45, "45m"),
        (20_160, "2wk"),
        (43_200, "30d"),
        (180, "3h"),
        (90, "90m"),
    ] {
        assert_eq!(window_length_label(minutes), expected, "{minutes}");
    }
    assert_eq!(window_minutes(WindowKind::Session), Some(300));
    assert_eq!(window_minutes(WindowKind::Weekly), Some(10_080));
    assert_eq!(
        window_minutes(WindowKind::Span(Duration::from_secs(7_200))),
        Some(120)
    );
    assert_eq!(window_minutes(WindowKind::Unknown), None);
}

/// Minutes are redrawn at the minute under a day, hours at the hour above, a
/// millisecond past the boundary so that the label has flipped.
#[test]
fn a_countdown_is_redrawn_when_it_next_reads_differently() {
    let now = at(0);
    for (resets, expected) in [
        (vec![at(5 * MINUTE + 12_000)], Some(12_001)),
        (vec![at(2 * HOUR)], Some(1)),
        (vec![at(2 * DAY + 5 * MINUTE)], Some(5 * MINUTE + 1)),
        (
            vec![at(2 * DAY + 5 * MINUTE), at(HOUR + 30_000)],
            Some(30_001),
        ),
        (vec![at(-MINUTE), now], None),
        (Vec::new(), None),
    ] {
        assert_eq!(
            next_change(now, &resets),
            expected.map(|delay| Duration::from_millis(delay as u64)),
            "{resets:?}"
        );
    }
}
