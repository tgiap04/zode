use agent_toolkit::token_stats::{Spent, Tokens};
use chrono::{FixedOffset, NaiveDate, TimeDelta};

use super::*;
use crate::FailureKind;

fn day(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, day).expect("a day in December")
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("a fixed instant")
}

fn spent(tokens: u64, unpriced: u64, cost: f64) -> Spent {
    Spent {
        requests: 1,
        tokens: Tokens {
            output: tokens,
            ..Tokens::default()
        },
        cost,
        unpriced,
    }
}

fn read(spent: Spent) -> (Option<i64>, bool, u64) {
    let read = ApiSpend::of(&spent, day(25));
    assert_eq!((read.day, read.prices_known), (day(25), true));
    let cost = read.cost.map(|cost| {
        assert_eq!((cost.exponent, cost.currency.as_ref()), (6, "USD"));
        cost.minor
    });
    (cost, read.partly_unpriced, read.tokens)
}

#[test]
fn an_unpriced_model_is_reported_as_unpriced_and_never_as_zero() {
    assert_eq!(read(spent(10, 0, 4.2)), (Some(4_200_000), false, 10));
    assert_eq!(read(spent(10, 3, 0.000_001_4)), (Some(1), true, 10));
    assert_eq!(read(spent(10, 10, 0.0)), (None, false, 10));
    assert_eq!(read(spent(0, 0, 0.0)), (None, false, 0));
    assert_eq!(read(spent(10, 0, f64::NAN)), (Some(0), false, 10));
    assert_eq!(read(spent(10, 0, -1.0)), (Some(0), false, 10));
    assert_eq!(read(spent(10, 0, f64::INFINITY)), (Some(0), false, 10));
}

#[test]
fn only_a_sign_in_that_bills_a_key_keeps_the_same_day_s_figure() {
    let held = ApiSpend::of(&spent(10, 0, 1.0), day(25));
    let billed = Failure::new(FailureKind::UsageUnavailable, "x").billed_by_api_key();
    let other = Failure::new(FailureKind::Network, "x");
    assert_eq!(
        kept(Some(held.clone()), &billed, day(25)),
        Some(held.clone())
    );
    assert_eq!(kept(Some(held.clone()), &billed, day(26)), None);
    assert_eq!(kept(Some(held), &other, day(25)), None);
    assert_eq!(kept(None, &billed, day(25)), None);
}

#[test]
fn today_begins_at_the_user_s_midnight_and_not_at_greenwich_s() {
    let east = FixedOffset::east_opt(7 * 60 * 60).expect("an offset");
    let west = FixedOffset::west_opt(5 * 60 * 60).expect("an offset");
    let now = at("2026-12-24T20:30:00Z");

    assert_eq!(day_of(now, &east), day(25));
    assert_eq!(start_of_day(now, &east), at("2026-12-24T17:00:00Z"));
    assert_eq!(day_of(now, &west), day(24));
    assert_eq!(start_of_day(now, &west), at("2026-12-24T05:00:00Z"));
    assert_eq!(day_of(now, &Utc), day(24));
    assert_eq!(start_of_day(now, &Utc), at("2026-12-24T00:00:00Z"));
    assert_eq!(
        start_of_day(at("2026-12-24T17:00:00Z"), &east),
        at("2026-12-24T17:00:00Z"),
        "midnight itself"
    );
}

/// M6: the statistics file is written when there is something new in it.
#[test]
fn the_statistics_file_is_written_only_when_the_logs_changed() {
    let directory = tempfile::tempdir().expect("a temp dir");
    let file = directory.path().join("stats.json");
    let logs = directory.path().join("logs");
    std::fs::create_dir_all(&logs).expect("a temp dir");
    let roots = [(Provider::Claude, logs.clone())];
    let transcript = logs.join("one.jsonl");
    std::fs::write(&transcript, "{}\n").expect("a temp file");

    refreshed(&file, &roots);
    assert!(file.exists(), "the control");

    std::fs::remove_file(&file).expect("a temp file");
    // What is on disk is what a second read starts from, so one is put back.
    refreshed(&file, &roots);
    let first = std::fs::read(&file).expect("saved");
    std::fs::write(&file, [first.as_slice(), b"\n"].concat()).expect("a temp file");
    refreshed(&file, &roots);
    assert_eq!(
        std::fs::read(&file).expect("saved").len(),
        first.len() + 1,
        "nothing changed, so nothing was written"
    );

    std::fs::write(&transcript, "{}\n{}\n").expect("a temp file");
    refreshed(&file, &roots);
    assert_ne!(std::fs::read(&file).expect("saved").len(), first.len() + 1);

    std::fs::write(&file, [first.as_slice(), b"\n"].concat()).expect("a temp file");
    refreshed(&file, &roots);
    std::fs::remove_file(&transcript).expect("a temp file");
    refreshed(&file, &roots);
    let emptied = std::fs::read_to_string(&file).expect("saved");
    assert!(
        !emptied.contains("one.jsonl"),
        "a transcript that went is dropped"
    );
}

/// M6: the two providers asking at once share one reading of the logs.
#[test]
fn one_reading_of_the_logs_serves_those_who_waited_for_it() {
    let shared = SharedScan::default();
    let scans = std::cell::Cell::new(0);
    let scan = || {
        scans.set(scans.get() + 1);
        [spent(scans.get(), 0, 1.0), spent(scans.get() * 10, 0, 1.0)]
    };
    let since = at("2026-12-25T00:00:00Z");

    let (first, second) = (shared.asked(), shared.asked());
    let found = shared.answer(first, since, scan);
    assert_eq!(shared.answer(second, since, scan), found);
    assert_eq!(scans.get(), 1);

    shared.answer(shared.asked(), since, scan);
    assert_eq!(scans.get(), 2, "asked afterwards, so read again");

    let asked = shared.asked();
    shared.answer(shared.asked(), since, scan);
    shared.answer(asked, since + TimeDelta::days(1), scan);
    assert_eq!(scans.get(), 4, "another day is another question");
}
