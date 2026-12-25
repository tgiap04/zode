use std::{cell::Cell, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use gpui::TestAppContext;

use super::*;
use crate::{FailureKind, UsageWindow, WindowKind};

const HOME: &str = "/made-up/claude-home";

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
        .expect("a fixed instant")
        .with_timezone(&Utc)
}

fn after(seconds: i64) -> DateTime<Utc> {
    start() + TimeDelta::seconds(seconds)
}

fn minutes(count: u64) -> Duration {
    Duration::from_secs(count * 60)
}

fn token() -> TokenFingerprint {
    TokenFingerprint::of("made-up-token")
}

fn windows() -> Reading {
    vec![UsageWindow {
        percent: 7,
        resets_at: None,
        label: None,
        kind: WindowKind::Session,
        short_of_full: false,
    }]
    .into()
}

/// The wait `held` names, for a home held by a rate limit.
fn waits(holds: &ClaudeHolds, at: DateTime<Utc>) -> Option<Duration> {
    match holds.held(HOME, token(), at) {
        Some(Err(Unavailable::RateLimited { retry_after })) => retry_after,
        _ => None,
    }
}

#[test]
fn a_rate_limit_waits_the_longer_of_the_server_s_wait_and_the_floor() {
    for (strikes, floor) in [(1, 5), (2, 15), (3, 30), (4, 60), (9, 60)] {
        assert_eq!(
            rate_limit_hold(strikes, None, 0.0),
            minutes(floor),
            "{strikes}"
        );
    }
    assert_eq!(rate_limit_hold(1, Some(Duration::ZERO), 0.0), minutes(5));
    assert_eq!(rate_limit_hold(1, Some(minutes(20)), 0.0), minutes(20));
    assert_eq!(rate_limit_hold(3, Some(minutes(20)), 0.0), minutes(30));
}

#[test]
fn the_spread_is_a_fifth_of_the_wait_and_two_minutes_at_most() {
    assert_eq!(
        rate_limit_hold(1, None, 0.5),
        minutes(5) + Duration::from_secs(30)
    );
    assert_eq!(rate_limit_hold(1, None, 1.0), minutes(6));
    assert_eq!(rate_limit_hold(4, None, 1.0), minutes(62));
    assert_eq!(rate_limit_hold(1, None, 7.0), minutes(6), "out of range");
}

#[test]
fn no_wait_is_longer_than_a_day() {
    let day = minutes(24 * 60);
    assert_eq!(
        rate_limit_hold(1, Some(Duration::from_secs(u64::MAX)), 1.0),
        day
    );
    assert_eq!(rate_limit_hold(1, Some(day), 1.0), day);
}

#[test]
fn a_held_home_answers_with_the_wait_left_whatever_the_token() {
    let holds = ClaudeHolds::default();
    assert_eq!(holds.rate_limited(HOME, None, 0.0, start()), minutes(5));
    assert_eq!(waits(&holds, after(60)), Some(minutes(4)));
    let other = TokenFingerprint::of("another-made-up-token");
    assert!(holds.held(HOME, other, after(60)).is_some());
    assert!(holds.held("/another/home", token(), after(60)).is_none());
    assert!(holds.held(HOME, token(), after(300)).is_none());
}

#[test]
fn a_second_rate_limit_waits_longer_and_a_success_takes_one_strike_off() {
    let holds = ClaudeHolds::default();
    holds.rate_limited(HOME, None, 0.0, start());
    assert_eq!(holds.rate_limited(HOME, None, 0.0, after(300)), minutes(15));

    let sent = holds.refusals(HOME);
    holds.answered(HOME, token(), &windows(), sent, after(2000));
    assert_eq!(
        holds.rate_limited(HOME, None, 0.0, after(3000)),
        minutes(15),
        "one strike off the two, and this is one more"
    );

    // Sent before that refusal, so it says nothing about it.
    holds.answered(HOME, token(), &windows(), sent, after(5000));
    assert_eq!(
        holds.rate_limited(HOME, None, 0.0, after(6000)),
        minutes(30)
    );
}

#[test]
fn a_shorter_wait_does_not_cut_a_longer_one_short() {
    let holds = ClaudeHolds::default();
    holds.rate_limited(HOME, Some(minutes(120)), 0.0, start());
    assert_eq!(holds.rate_limited(HOME, None, 0.0, after(60)), minutes(119));
}

#[test]
fn an_answer_is_reused_for_under_ten_seconds() {
    let holds = ClaudeHolds::default();
    holds.answered(HOME, token(), &windows(), 0, start());
    assert_eq!(holds.held(HOME, token(), after(9)), Some(Ok(windows())));
    assert_eq!(holds.held(HOME, token(), after(10)), None);
    assert_eq!(
        holds.held(HOME, token(), after(-60)),
        None,
        "a clock set back"
    );
    let other = TokenFingerprint::of("another-made-up-token");
    assert_eq!(holds.held(HOME, other, after(1)), None);
}

#[test]
fn a_rate_limit_drops_the_answer_before_it() {
    let holds = ClaudeHolds::default();
    holds.answered(HOME, token(), &windows(), 0, start());
    holds.rate_limited(HOME, None, 0.0, after(1));
    assert_eq!(
        waits(&holds, after(2)).map(|wait| wait.as_secs()),
        Some(299)
    );
}

#[test]
fn a_refused_token_is_held_until_it_changes() {
    for refusal in [
        Unavailable::Unauthorized(token()),
        Unavailable::MissingScope,
    ] {
        let holds = ClaudeHolds::default();
        holds.refused(HOME, &refusal, token());
        assert_eq!(
            holds.held(HOME, token(), after(30 * 24 * 3600)),
            Some(Err(refusal.clone()))
        );
        let other = TokenFingerprint::of("another-made-up-token");
        assert_eq!(holds.held(HOME, other, start()), None);
        assert_eq!(holds.held("/another/home", token(), start()), None);
    }
}

#[test]
fn a_home_keeps_the_last_sixty_four_refused_tokens() {
    let holds = ClaudeHolds::default();
    let numbered = |number: u32| TokenFingerprint::of(&format!("made-up-{number}"));
    for number in 0..65 {
        holds.refused(
            HOME,
            &Unavailable::Unauthorized(numbered(number)),
            numbered(number),
        );
    }
    assert_eq!(holds.held(HOME, numbered(0), start()), None);
    for number in 1..65 {
        assert!(
            holds.held(HOME, numbered(number), start()).is_some(),
            "{number}"
        );
    }
}

/// Admits a request that answers `answer`, and says whether it was sent.
async fn admitted(
    holds: &ClaudeHolds,
    answer: Result<Reading, Unavailable>,
) -> (bool, Result<Reading, Unavailable>) {
    let sent = Cell::new(false);
    let result = holds
        .admit(HOME, token(), async {
            sent.set(true);
            answer
        })
        .await;
    (sent.get(), result)
}

#[gpui::test]
async fn a_refusal_stops_the_requests_that_follow(_cx: &mut TestAppContext) {
    let holds = ClaudeHolds::default();
    let refusal = Unavailable::Unauthorized(token());
    assert_eq!(
        admitted(&holds, Err(refusal.clone())).await,
        (true, Err(refusal.clone()))
    );
    assert_eq!(admitted(&holds, Ok(windows())).await, (false, Err(refusal)));
}

#[gpui::test]
async fn a_rate_limit_is_answered_with_the_wait_it_is_held_for(_cx: &mut TestAppContext) {
    let holds = ClaudeHolds::default();
    let limited = Unavailable::RateLimited { retry_after: None };
    let (sent, answer) = admitted(&holds, Err(limited)).await;
    assert!(sent);
    let Err(Unavailable::RateLimited {
        retry_after: Some(wait),
    }) = answer
    else {
        panic!("{answer:?}");
    };
    assert!(wait >= minutes(5) && wait <= minutes(6), "{wait:?}");
    let (sent, answer) = admitted(&holds, Ok(windows())).await;
    assert!(!sent, "{answer:?}");
}

#[gpui::test]
async fn switched_off_nothing_is_sent_and_a_request_in_flight_is_dropped(cx: &mut TestAppContext) {
    let holds = ClaudeHolds::default();
    let off = |answer: &Result<Reading, Unavailable>| {
        matches!(
            answer,
            Err(Unavailable::Request(failure))
                if failure.kind == FailureKind::UsageUnavailable
                    && failure.message.as_str() == POLLING_OFF
                    && failure.unavailable
        )
    };

    let in_flight = cx.background_executor.spawn({
        let holds = holds.clone();
        async move { holds.admit(HOME, token(), futures::future::pending()).await }
    });
    cx.run_until_parked();
    holds.set_polling(false);
    cx.run_until_parked();
    let dropped = futures::FutureExt::now_or_never(in_flight);
    assert!(dropped.as_ref().is_some_and(off), "{dropped:?}");

    let (sent, answer) = admitted(&holds, Ok(windows())).await;
    assert!(!sent && off(&answer), "{answer:?}");

    holds.set_polling(true);
    assert_eq!(admitted(&holds, Ok(windows())).await, (true, Ok(windows())));
}

#[test]
fn a_hold_outlives_a_clock_stepped_back_a_second() {
    let holds = ClaudeHolds::default();
    holds.rate_limited(HOME, None, 0.0, start());

    assert_eq!(waits(&holds, after(-1)), Some(minutes(5)));
    assert_eq!(waits(&holds, after(298)), Some(Duration::from_secs(1)));
    assert_eq!(waits(&holds, after(299)), None, "its length after the step");
}

#[test]
fn a_clock_set_back_a_day_leaves_a_hold_its_own_length_and_no_more() {
    let holds = ClaudeHolds::default();
    holds.rate_limited(HOME, None, 0.0, start());
    let back = -24 * 60 * 60;

    // Found after four of its five minutes: counted again, not dropped.
    assert_eq!(waits(&holds, after(240)), Some(minutes(1)), "the control");
    assert_eq!(waits(&holds, after(back)), Some(minutes(5)));
    assert_eq!(waits(&holds, after(back + 240)), Some(minutes(1)));
    assert_eq!(waits(&holds, after(back + 300)), None);
}

#[gpui::test]
async fn no_request_goes_out_for_a_clock_set_back_under_a_hold(_cx: &mut TestAppContext) {
    let holds = ClaudeHolds::default();
    // Set by a clock a day ahead of the one the request is made by.
    holds.rate_limited(HOME, None, 0.0, Utc::now() + TimeDelta::days(1));

    let (sent, answer) = admitted(&holds, Ok(windows())).await;

    assert!(!sent);
    let Err(Unavailable::RateLimited {
        retry_after: Some(wait),
    }) = answer
    else {
        panic!("{answer:?}");
    };
    assert!(
        wait <= minutes(5),
        "not the day the clock was wrong: {wait:?}"
    );
}

/// What a read that asks for no grants brings says nothing of those held.
#[test]
fn a_read_without_grants_keeps_the_grants_of_the_last_one() {
    let holds = ClaudeHolds::default();
    let with_grants = Reading {
        resets: Some(crate::usage_resets::Resets::Claude(
            crate::claude_resets::tests::session_resets("grant"),
        )),
        ..windows()
    };
    holds.answered(HOME, token(), &with_grants, 0, start());
    holds.answered(HOME, token(), &windows(), 0, after(60));
    let last = holds.last_reading(HOME, token()).expect("a reading");
    assert_eq!(last.resets, with_grants.resets);
}
