//! The pacing of the other accounts' reads, from Orca's
//! `service-inactive-claude-fetch.ts`: one a minute for each, two seconds
//! between them, and none past a refusal or a named wait.

use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};

use super::*;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 12, 0, 0).unwrap()
}

fn seconds(seconds: i64) -> DateTime<Utc> {
    now() + TimeDelta::seconds(seconds)
}

fn fresh() -> Candidate {
    Candidate::default()
}

fn asked(at: i64) -> Candidate {
    Candidate {
        asked_at: Some(seconds(at)),
        ..fresh()
    }
}

#[test]
fn accounts_are_asked_one_at_a_time_two_seconds_apart() {
    assert_eq!(
        next_read(&[fresh(), fresh()], None, None, now()),
        Step::Read(0)
    );
    let two = [asked(0), fresh()];
    for (sent, expected) in [
        (0, Step::Wait(Duration::from_secs(2))),
        (-1, Step::Wait(Duration::from_secs(1))),
        (-2, Step::Read(1)),
    ] {
        assert_eq!(
            next_read(&two, Some(seconds(sent)), None, now()),
            expected,
            "{sent}"
        );
    }
}

#[test]
fn an_account_asked_in_the_last_minute_is_left_alone() {
    assert_eq!(next_read(&[asked(-59)], None, None, now()), Step::Done);
    assert_eq!(next_read(&[asked(-60)], None, None, now()), Step::Read(0));
    // A clock that went back does not leave it alone for longer.
    assert_eq!(next_read(&[asked(30)], None, None, now()), Step::Read(0));
}

#[test]
fn the_selected_account_its_home_and_a_named_wait_are_skipped() {
    let skipped = [
        Candidate {
            selected: true,
            ..fresh()
        },
        Candidate {
            shares_selected_home: true,
            ..fresh()
        },
        Candidate {
            retry_at: Some(seconds(1)),
            ..fresh()
        },
    ];
    // Nothing left to ask, so there is no wait for the stagger either.
    assert_eq!(next_read(&skipped, Some(now()), None, now()), Step::Done);

    let mut with_one = skipped.to_vec();
    with_one.push(Candidate {
        retry_at: Some(now()),
        ..fresh()
    });
    assert_eq!(next_read(&with_one, None, None, now()), Step::Read(3));
}

#[test]
fn a_stopped_sweep_asks_nothing_until_its_time() {
    assert_eq!(
        next_read(&[fresh()], None, Some(seconds(1)), now()),
        Step::Done
    );
    assert_eq!(
        next_read(&[fresh()], None, Some(now()), now()),
        Step::Read(0)
    );
}
