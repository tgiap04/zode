use chrono::{DateTime, TimeDelta, Utc};

use super::*;
use crate::{Failure, FailureKind, Outcome, usage_store::LocalAgent};

const CLAUDE: Agent = Agent::Claude;
const CODEX: Agent = Agent::Codex;
const ANTIGRAVITY: Agent = Agent::Local(LocalAgent::Antigravity);
const GEMINI: Agent = Agent::Local(LocalAgent::Gemini);
const EVERY: [Agent; 4] = [CLAUDE, CODEX, ANTIGRAVITY, GEMINI];

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
        .expect("a fixed instant")
        .with_timezone(&Utc)
}

fn after(seconds: i64) -> DateTime<Utc> {
    start() + TimeDelta::seconds(seconds)
}

fn read() -> Outcome {
    Outcome::Windows(Vec::new().into())
}

fn failed(kind: FailureKind) -> Outcome {
    Outcome::Keep(Failure::new(kind, "x"))
}

fn cleared(kind: FailureKind) -> Outcome {
    Outcome::Clear(Failure::new(kind, "x"))
}

fn paced(agent: Agent, outcomes: &[(Outcome, i64)]) -> (Agent, Pace) {
    let mut pace = Pace::default();
    for (outcome, at) in outcomes {
        pace.note(agent, outcome, after(*at));
    }
    (agent, pace)
}

fn planned(states: &[(Agent, Pace)], trigger: Trigger, at: i64) -> Vec<Agent> {
    plan(states, trigger, after(at)).agents
}

#[test]
fn the_retry_wait_doubles_from_half_a_minute_to_a_quarter_hour() {
    let waits: Vec<u64> = (1..=9)
        .map(|streak| retry_delay(streak).as_secs())
        .collect();
    assert_eq!(waits, [30, 60, 120, 240, 480, 900, 900, 900, 900]);
    assert_eq!(retry_delay(0).as_secs(), 30);
    assert_eq!(retry_delay(u32::MAX).as_secs(), 900);
}

#[test]
fn a_store_that_has_read_nothing_reads_everything() {
    let states = EVERY.map(|agent| (agent, Pace::default()));
    let plan = plan(&states, Trigger::Activation, start());
    assert_eq!(plan.agents, EVERY);
    assert!(plan.full);
}

#[test]
fn a_window_coming_back_reads_only_what_is_five_minutes_old() {
    let states = EVERY.map(|agent| paced(agent, &[(read(), 0)]));
    assert_eq!(planned(&states, Trigger::Activation, 4 * 60 + 59), []);

    let back = plan(&states, Trigger::Activation, after(5 * 60 + 1));
    assert_eq!(back.agents, EVERY);
    assert!(back.full);
}

#[test]
fn a_claude_read_of_late_is_left_out_of_a_read_of_everything() {
    let states = [
        paced(CLAUDE, &[(read(), 4 * 60)]),
        paced(CODEX, &[(read(), 0)]),
        paced(GEMINI, &[(read(), 0)]),
    ];
    assert_eq!(
        planned(&states, Trigger::Activation, 5 * 60 + 1),
        [CODEX, GEMINI]
    );
    assert_eq!(
        planned(&states, Trigger::Scheduled, 5 * 60 + 1),
        [CLAUDE, CODEX, GEMINI],
        "the regular poll asks it whatever its age"
    );
}

#[test]
fn a_cleared_reading_is_due_like_a_good_one() {
    let states = [paced(CODEX, &[(cleared(FailureKind::CliUnavailable), 0)])];
    assert_eq!(planned(&states, Trigger::Activation, 299), []);
    assert_eq!(planned(&states, Trigger::Activation, 300), [CODEX]);
    assert_eq!(planned(&states, Trigger::Retry, 3600), []);
}

#[test]
fn a_failed_read_of_one_of_the_three_is_asked_again_alone() {
    for agent in [CLAUDE, CODEX, ANTIGRAVITY] {
        let states = [
            paced(agent, &[(failed(FailureKind::Network), 0)]),
            paced(GEMINI, &[(read(), 0)]),
        ];
        for trigger in [Trigger::Retry, Trigger::Activation] {
            assert_eq!(planned(&states, trigger, 29), [], "{agent:?} {trigger:?}");
            let due = plan(&states, trigger, after(30));
            assert_eq!(due.agents, [agent], "{trigger:?}");
            assert!(!due.full);
        }
    }
}

#[test]
fn each_failure_in_a_row_waits_longer_and_a_success_starts_over() {
    let twice = [paced(
        CODEX,
        &[
            (failed(FailureKind::Server), 0),
            (failed(FailureKind::Server), 30),
        ],
    )];
    assert_eq!(planned(&twice, Trigger::Retry, 30 + 59), []);
    assert_eq!(planned(&twice, Trigger::Retry, 30 + 60), [CODEX]);

    let again = [paced(
        CODEX,
        &[
            (failed(FailureKind::Server), 0),
            (failed(FailureKind::Server), 30),
            (read(), 90),
            (failed(FailureKind::Server), 400),
        ],
    )];
    assert_eq!(planned(&again, Trigger::Retry, 430), [CODEX]);
}

#[test]
fn any_other_agent_is_asked_again_only_with_everything_after_five_minutes() {
    let states = [
        paced(GEMINI, &[(failed(FailureKind::Network), 0)]),
        paced(CODEX, &[(read(), 200)]),
    ];
    assert_eq!(planned(&states, Trigger::Retry, 3600), []);
    assert_eq!(planned(&states, Trigger::Activation, 299), []);
    assert_eq!(planned(&states, Trigger::Activation, 300), [GEMINI, CODEX]);
}

#[test]
fn the_server_s_wait_holds_off_every_read_nobody_asked_for() {
    let waiting = Outcome::Keep(Failure {
        retry_at: Some(after(1200)),
        ..Failure::new(FailureKind::RateLimited, "x")
    });
    let states = [paced(CLAUDE, &[(waiting, 0)]), paced(CODEX, &[(read(), 0)])];
    assert_eq!(planned(&states, Trigger::Retry, 1199), []);
    assert_eq!(planned(&states, Trigger::Activation, 600), [CODEX]);
    assert_eq!(planned(&states, Trigger::Scheduled, 900), [CODEX]);
    assert_eq!(planned(&states, Trigger::Retry, 1200), [CLAUDE]);
    assert_eq!(planned(&states, Trigger::Manual, 1), [CLAUDE, CODEX]);
}

#[test]
fn failures_the_timer_cannot_mend_are_never_retried_by_it() {
    let never = [
        (CODEX, failed(FailureKind::MissingScope)),
        (CODEX, failed(FailureKind::NoSubscription)),
        (CODEX, failed(FailureKind::UsageUnavailable)),
        (CODEX, failed(FailureKind::DelegatedRefresh)),
        (CODEX, failed(FailureKind::NeedsPermission)),
        (CLAUDE, failed(FailureKind::MissingScope)),
        (CLAUDE, failed(FailureKind::StaleToken)),
        (CLAUDE, failed(FailureKind::MissingCredentials)),
    ];
    for (agent, outcome) in never {
        let states = [paced(agent, &[(outcome.clone(), 0)])];
        assert_eq!(
            planned(&states, Trigger::Retry, 24 * 3600),
            [],
            "{agent:?} {outcome:?}"
        );
        assert_eq!(
            next_wake(&states, Some(start()), after(1)),
            after(900),
            "only the regular poll is waited for: {agent:?} {outcome:?}"
        );
    }
}

#[test]
fn a_held_claude_sign_in_is_looked_at_again_alone_five_minutes_on() {
    for kind in [
        FailureKind::StaleToken,
        FailureKind::MissingCredentials,
        FailureKind::MissingScope,
    ] {
        let states = [
            paced(CLAUDE, &[(failed(kind), 0)]),
            paced(CODEX, &[(read(), 200)]),
        ];
        assert_eq!(planned(&states, Trigger::Activation, 299), [], "{kind:?}");
        let due = plan(&states, Trigger::Activation, after(300));
        assert_eq!(due.agents, [CLAUDE], "{kind:?}");
        assert!(!due.full);
    }
    let codex = [paced(CODEX, &[(failed(FailureKind::StaleToken), 0)])];
    assert_eq!(
        planned(&codex, Trigger::Retry, 30),
        [CODEX],
        "only Claude's lapsed token is one the timer leaves alone"
    );
}

#[test]
fn the_timer_is_set_for_the_sooner_of_the_poll_and_a_retry() {
    let fine = [paced(CODEX, &[(read(), 0)])];
    assert_eq!(next_wake(&fine, None, start()), after(1), "start up");
    assert_eq!(next_wake(&fine, Some(start()), after(10)), after(900));
    assert!(!regular_due(start(), after(899)));
    assert!(regular_due(start(), after(900)));

    let failing = [paced(CODEX, &[(failed(FailureKind::Network), 100)])];
    assert_eq!(next_wake(&failing, Some(start()), after(101)), after(130));
    assert_eq!(
        next_wake(&failing, Some(start()), after(500)),
        after(530),
        "an overdue retry is half a minute off, not now"
    );
    let gemini = [paced(GEMINI, &[(failed(FailureKind::Network), 0)])];
    assert_eq!(next_wake(&gemini, Some(start()), after(1)), after(900));
}

#[test]
fn a_clock_set_back_neither_stops_nor_hurries_the_reads() {
    let fine = [paced(CODEX, &[(read(), 0)])];
    assert_eq!(planned(&fine, Trigger::Activation, -3600), [CODEX]);
    assert!(regular_due(start(), after(-3600)));

    let failing = [paced(CODEX, &[(failed(FailureKind::Network), 0)])];
    assert_eq!(
        next_wake(&failing, Some(start()), after(-3600)),
        after(-3600 + 30)
    );
}

#[test]
fn numbers_a_session_brought_end_the_retries() {
    let (agent, mut pace) = paced(CLAUDE, &[(failed(FailureKind::Network), 0)]);
    pace.note_reported();
    assert_eq!(planned(&[(agent, pace)], Trigger::Retry, 3600), []);

    let mut unread = Pace::default();
    unread.note_reported();
    assert_eq!(
        planned(&[(CLAUDE, unread)], Trigger::Activation, 0),
        [CLAUDE],
        "the server has still not been asked"
    );

    let mut outlived = Pace::default();
    outlived.note_outlived(Some(after(600)), start());
    let states = [(CLAUDE, outlived)];
    assert_eq!(planned(&states, Trigger::Retry, 3600), []);
    assert_eq!(planned(&states, Trigger::Activation, 599), []);
    assert_eq!(planned(&states, Trigger::Activation, 600), [CLAUDE]);
}

#[test]
fn a_claude_held_beside_live_numbers_leaves_the_others_to_their_own_age() {
    let mut claude = Pace::default();
    claude.note_outlived(Some(after(1200)), after(0));
    let states = [(CLAUDE, claude), paced(CODEX, &[(read(), 550)])];

    assert_eq!(planned(&states, Trigger::Activation, 600), []);
    assert_eq!(
        planned(&states, Trigger::Activation, 851),
        [CODEX],
        "read for its own age, with Claude left to its wait"
    );
}

/// A wait is never dropped for a clock set back, and never lasts as long as
/// the clock was wrong: it is counted again from the time it is found.
#[test]
fn a_server_s_wait_is_counted_again_from_a_clock_set_back_under_it() {
    let limited = Outcome::Keep(
        Failure::new(FailureKind::RateLimited, "x")
            .retry_after(Some(std::time::Duration::from_secs(600)), after(0)),
    );
    for back in [-1, -24 * 60 * 60] {
        let (agent, mut pace) = paced(CLAUDE, &[(limited.clone(), 0)]);
        pace.take_up_the_clock(after(back));

        assert!(!pace.may_ask(after(back)), "{back}");
        assert!(!pace.may_ask(after(back + 599)), "{back}");
        assert!(pace.may_ask(after(back + 600)), "{back}");
        assert_eq!(
            planned(&[(agent, pace)], Trigger::Activation, back + 599),
            []
        );
        assert_eq!(
            planned(&[(agent, pace)], Trigger::Activation, back + 600),
            [CLAUDE]
        );
    }
}

#[test]
fn grok_s_and_kimi_s_failures_are_retried_on_their_own_by_the_timer() {
    let grok = Agent::Local(LocalAgent::Grok);
    let kimi = Agent::Local(LocalAgent::Kimi);
    for agent in [grok, kimi] {
        let states = [paced(agent, &[(failed(FailureKind::Network), 0)])];
        assert_eq!(planned(&states, Trigger::Retry, 30), [agent]);
    }
    // Grok's renewal is run from here, so the timer may end its lapse; Kimi's
    // waits for Kimi to be run.
    let states = [
        paced(grok, &[(failed(FailureKind::DelegatedRefresh), 0)]),
        paced(kimi, &[(failed(FailureKind::DelegatedRefresh), 0)]),
    ];
    assert_eq!(planned(&states, Trigger::Retry, 30), [grok]);

    for agent in [LocalAgent::Muse, LocalAgent::MistralVibe] {
        let states = [paced(
            Agent::Local(agent),
            &[(failed(FailureKind::Network), 0)],
        )];
        assert_eq!(planned(&states, Trigger::Retry, 30), []);
    }
}

/// Asked anew at every pass of the loop, a time ahead of the clock would put
/// the retry off each time.
#[test]
fn a_clock_set_back_does_not_put_a_retry_off_for_ever() {
    let network = || failed(FailureKind::Network);
    let (agent, mut pace) = paced(CODEX, &[(network(), 0), (network(), 0), (network(), 0)]);
    let mut woke = false;
    let mut now = -3600;
    for _ in 0..5 {
        pace.take_up_the_clock(after(now));
        let at = next_wake(&[(agent, pace)], Some(start()), after(now));
        now += 60;
        woke |= after(now) >= at;
    }
    assert!(woke);
}
