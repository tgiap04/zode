//! How long the numbers already on screen outlive a read that failed.

use chrono::{DateTime, TimeDelta, Utc};
use project::CLAUDE_CODE_AGENT_ID;

use crate::{
    Failure, FailureKind, UsageWindow,
    usage_agents::{GROK_AGENT_ID, MISTRAL_VIBE_AGENT_ID},
    usage_schedule,
};

/// How long numbers stay after an ordinary failure.
const SHORT_KEEP: TimeDelta = TimeDelta::minutes(30);
/// How long they stay after a failure that passes by itself: a rate limit, or
/// a token the agent renews the next time it runs.
const LONG_KEEP: TimeDelta = TimeDelta::hours(24);

/// The windows of `windows` that have not reset by `now`. One that has is
/// dropped rather than zeroed: nothing says how full its successor is.
pub(crate) fn current(mut windows: Vec<UsageWindow>, now: DateTime<Utc>) -> Vec<UsageWindow> {
    windows.retain(|window| window.resets_at.is_none_or(|resets_at| resets_at > now));
    windows
}

/// What of `agent`'s previous windows, read at `fetched_at`, stays after
/// `failure`.
pub(crate) fn retain(
    agent: &str,
    windows: Vec<UsageWindow>,
    fetched_at: Option<DateTime<Utc>>,
    failure: &Failure,
    now: DateTime<Utc>,
) -> Vec<UsageWindow> {
    if still_kept(agent, fetched_at, failure, now) {
        current(windows, now)
    } else {
        Vec::new()
    }
}

/// Whether what was read at `fetched_at` still stands after `failure`.
pub(crate) fn still_kept(
    agent: &str,
    fetched_at: Option<DateTime<Utc>>,
    failure: &Failure,
    now: DateTime<Utc>,
) -> bool {
    let keep_for = match failure.kind {
        // Grok's and Vibe's lapses are not waited out: Orca drops their numbers
        // with any other failure's.
        FailureKind::DelegatedRefresh
            if agent == GROK_AGENT_ID || agent == MISTRAL_VIBE_AGENT_ID =>
        {
            SHORT_KEEP
        }
        FailureKind::RateLimited | FailureKind::DelegatedRefresh => LONG_KEEP,
        // Only Claude's lapsed token is one its CLI is known to renew.
        FailureKind::StaleToken if agent == CLAUDE_CODE_AGENT_ID => LONG_KEEP,
        _ => SHORT_KEEP,
    };
    fetched_at
        .and_then(|fetched_at| usage_schedule::age_of(fetched_at, now))
        .is_some_and(|age| age <= keep_for)
}

#[cfg(test)]
mod tests {
    use project::{AgentId, CLAUDE_CODE_AGENT_ID as CLAUDE, CURSOR_AGENT_ID as CURSOR};

    use super::*;
    use crate::{FailureKind, Outcome, SourceState, WindowKind};

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("a fixed instant")
            .with_timezone(&Utc)
    }

    fn fetched() -> DateTime<Utc> {
        at("2026-12-01T00:00:00Z")
    }

    fn window(percent: u8, resets_at: Option<DateTime<Utc>>) -> UsageWindow {
        UsageWindow {
            percent,
            resets_at,
            label: None,
            kind: WindowKind::Session,
            short_of_full: false,
        }
    }

    /// A clock set back leaves the time of a read ahead of it.
    #[test]
    fn numbers_from_ahead_of_the_clock_are_not_kept_past_a_failure() {
        let failure = Failure::new(FailureKind::RateLimited, "x");
        let read_at = fetched() + chrono::TimeDelta::days(1);
        assert!(!still_kept(CLAUDE, Some(read_at), &failure, fetched()));
    }

    fn kept(agent: &str, kind: FailureKind, age_seconds: i64) -> bool {
        !retain(
            agent,
            vec![window(40, None)],
            Some(fetched()),
            &Failure::new(kind, "x"),
            fetched() + TimeDelta::seconds(age_seconds),
        )
        .is_empty()
    }

    #[test]
    fn an_ordinary_failure_keeps_the_numbers_for_half_an_hour() {
        for kind in [
            FailureKind::Network,
            FailureKind::Server,
            FailureKind::Parse,
            FailureKind::Unknown,
            FailureKind::MissingScope,
            FailureKind::KeychainUnavailable,
        ] {
            assert!(kept(CLAUDE, kind, 29 * 60 + 59), "{kind:?}");
            assert!(kept(CLAUDE, kind, 30 * 60), "{kind:?}");
            assert!(!kept(CLAUDE, kind, 30 * 60 + 1), "{kind:?}");
        }
    }

    #[test]
    fn a_failure_that_passes_by_itself_keeps_the_numbers_for_a_day() {
        const DAY: i64 = 24 * 60 * 60;
        for kind in [
            FailureKind::RateLimited,
            FailureKind::StaleToken,
            FailureKind::DelegatedRefresh,
        ] {
            assert!(kept(CLAUDE, kind, DAY - 1), "{kind:?}");
            assert!(kept(CLAUDE, kind, DAY), "{kind:?}");
            assert!(!kept(CLAUDE, kind, DAY + 1), "{kind:?}");
        }
    }

    #[test]
    fn grok_s_and_vibe_s_lapsed_sign_ins_are_waited_out_for_half_an_hour() {
        for agent in ["grok", "mistral-vibe"] {
            assert!(
                kept(agent, FailureKind::DelegatedRefresh, 30 * 60),
                "{agent}"
            );
            assert!(
                !kept(agent, FailureKind::DelegatedRefresh, 30 * 60 + 1),
                "{agent}"
            );
        }
        assert!(kept("kimi", FailureKind::DelegatedRefresh, 24 * 60 * 60));
    }

    #[test]
    fn only_claude_s_refused_token_is_waited_out_for_a_day() {
        assert!(!kept(CURSOR, FailureKind::StaleToken, 30 * 60 + 1));
        assert!(kept(CURSOR, FailureKind::StaleToken, 30 * 60));
    }

    #[test]
    fn a_window_past_its_reset_goes_and_the_others_stay() {
        let now = fetched() + TimeDelta::minutes(5);
        let left = retain(
            CLAUDE,
            vec![
                window(1, Some(now - TimeDelta::seconds(1))),
                window(2, Some(now)),
                window(3, Some(now + TimeDelta::seconds(1))),
                window(4, None),
            ],
            Some(fetched()),
            &Failure::new(FailureKind::Network, "x"),
            now,
        );
        let percents: Vec<u8> = left.iter().map(|window| window.percent).collect();
        assert_eq!(percents, [3, 4]);
    }

    #[test]
    fn numbers_nobody_can_date_are_not_kept() {
        let left = retain(
            CLAUDE,
            vec![window(40, None)],
            None,
            &Failure::new(FailureKind::Network, "x"),
            fetched(),
        );
        assert!(left.is_empty());
    }

    fn source() -> SourceState {
        SourceState::new(AgentId::new(CLAUDE.to_string()))
    }

    fn read(windows: Vec<UsageWindow>) -> Outcome {
        Outcome::Windows(windows.into())
    }

    fn failed(kind: FailureKind) -> Outcome {
        Outcome::Keep(Failure::new(kind, "x"))
    }

    #[test]
    fn a_failure_leaves_the_time_of_the_last_success() {
        let mut source = source();
        source.apply(read(vec![window(40, None)]), fetched());
        source.apply(
            failed(FailureKind::Network),
            fetched() + TimeDelta::minutes(10),
        );
        assert_eq!(source.fetched_at, Some(fetched()));
        assert_eq!(source.windows.len(), 1);

        source.apply(
            failed(FailureKind::Network),
            fetched() + TimeDelta::minutes(31),
        );
        assert!(source.windows.is_empty(), "half an hour after the success");
        assert_eq!(source.fetched_at, Some(fetched()));
        assert_eq!(
            source.failure.map(|failure| failure.kind),
            Some(FailureKind::Network),
            "the failure stays to say why there is nothing"
        );
    }

    #[test]
    fn a_clearing_failure_empties_at_once() {
        for kind in [
            FailureKind::MissingCredentials,
            FailureKind::UsageUnavailable,
            FailureKind::NoSubscription,
            FailureKind::CliUnavailable,
            FailureKind::StaleToken,
        ] {
            let mut source = source();
            source.apply(read(vec![window(40, None)]), fetched());
            source.apply(Outcome::Clear(Failure::new(kind, "x")), fetched());
            assert!(source.windows.is_empty(), "{kind:?}");
            assert_eq!(source.fetched_at, None, "{kind:?}");
        }
    }

    #[test]
    fn a_fresh_answer_never_shows_a_window_that_has_reset() {
        let mut source = source();
        source.apply(
            read(vec![
                window(90, Some(fetched() - TimeDelta::seconds(1))),
                window(10, Some(fetched() + TimeDelta::hours(1))),
            ]),
            fetched(),
        );
        let percents: Vec<u8> = source.windows.iter().map(|window| window.percent).collect();
        assert_eq!(percents, [10]);
    }

    #[test]
    fn numbers_a_running_session_reported_are_dated_from_its_report() {
        let mut source = source();
        source.apply(read(vec![window(40, None)]), fetched());
        source.reported_at = Some(fetched() + TimeDelta::minutes(20));
        source.apply(
            failed(FailureKind::Network),
            fetched() + TimeDelta::minutes(45),
        );
        assert_eq!(source.windows.len(), 1);
    }
}
