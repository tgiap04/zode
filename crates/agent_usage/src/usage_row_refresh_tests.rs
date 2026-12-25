//! The rows that offer to read one agent again, from the table of Orca's
//! `usage-row-actions.ts`.

use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};
use project::{
    ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, AgentId, CLAUDE_CODE_AGENT_ID as CLAUDE,
    CODEX_AGENT_ID as CODEX, COPILOT_AGENT_ID as COPILOT, CURSOR_AGENT_ID as CURSOR,
    GEMINI_AGENT_ID as GEMINI, OPENCODE_AGENT_ID as OPENCODE,
};

use super::offers_refresh;
use crate::{Failure, FailureKind, SourceState, UsageWindow, WindowKind};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 12, 0, 0).unwrap()
}

fn read(agent: &str, percent: u8, resets_in_minutes: Option<i64>) -> SourceState {
    SourceState {
        windows: vec![UsageWindow {
            percent,
            resets_at: resets_in_minutes.map(|minutes| now() + TimeDelta::minutes(minutes)),
            label: None,
            kind: WindowKind::Session,
            short_of_full: false,
        }],
        fetched_at: Some(now()),
        ..SourceState::new(AgentId::new(agent.to_string()))
    }
}

fn with_failure(mut source: SourceState, kind: FailureKind) -> SourceState {
    source.failure = Some(Failure::new(kind, "made up"));
    source
}

fn failed(agent: &str, kind: FailureKind) -> SourceState {
    with_failure(SourceState::new(AgentId::new(agent.to_string())), kind)
}

#[test]
fn a_spent_or_lapsed_window_offers_a_refresh_for_the_agents_that_can_be_read_again() {
    for agent in [
        CLAUDE,
        CODEX,
        ANTIGRAVITY,
        COPILOT,
        CURSOR,
        OPENCODE,
        "kimi",
        "zcode",
        "deepseek",
        "grok",
    ] {
        assert!(
            offers_refresh(&read(agent, 100, Some(60)), now()),
            "{agent}"
        );
        assert!(offers_refresh(&read(agent, 1, Some(0)), now()), "{agent}");
    }
    assert!(!offers_refresh(&read(GEMINI, 100, Some(60)), now()));
}

#[test]
fn a_window_with_room_and_its_reset_ahead_offers_none() {
    assert!(!offers_refresh(&read(CLAUDE, 99, Some(60)), now()));
    assert!(!offers_refresh(&read(CLAUDE, 0, Some(-60)), now()));
    assert!(!offers_refresh(&read(CLAUDE, 50, None), now()));
}

#[test]
fn a_failure_offers_a_refresh_only_where_another_read_could_end_it() {
    use FailureKind::*;
    for kind in [Network, Server, Parse, Unknown] {
        assert!(offers_refresh(&failed(CLAUDE, kind), now()), "{kind:?}");
    }
    for kind in [
        Deferred,
        StaleToken,
        DelegatedRefresh,
        KeychainUnavailable,
        CliUnavailable,
        UsageUnavailable,
        MissingCredentials,
        NoSubscription,
        NeedsPermission,
    ] {
        assert!(!offers_refresh(&failed(CLAUDE, kind), now()), "{kind:?}");
    }
    // Signed out, waiting for Codex, or with no usage to read.
    for kind in [StaleToken, DelegatedRefresh, UsageUnavailable] {
        assert!(
            !offers_refresh(&with_failure(read(CODEX, 100, Some(60)), kind), now()),
            "{kind:?}"
        );
    }
    assert!(!offers_refresh(&failed(CURSOR, StaleToken), now()));
    assert!(offers_refresh(&failed(COPILOT, StaleToken), now()));
}

#[test]
fn a_rate_limit_offers_a_refresh_once_its_wait_is_over() {
    let limited = |wait: Option<i64>| {
        let mut source = failed(CODEX, FailureKind::RateLimited);
        if let Some(failure) = &mut source.failure {
            failure.retry_at = wait.map(|seconds| now() + TimeDelta::seconds(seconds));
        }
        source
    };
    assert!(!offers_refresh(&limited(None), now()));
    assert!(!offers_refresh(&limited(Some(1)), now()));
    assert!(offers_refresh(&limited(Some(0)), now()));
}

#[test]
fn an_unread_cleared_or_signed_out_agent_offers_none() {
    let unread = SourceState::new(AgentId::new(CLAUDE.to_string()));
    assert!(!offers_refresh(&unread, now()));
    // Settled, so there is nothing another read could bring; a failed attempt
    // of the same kind may go better.
    for kind in [FailureKind::CliUnavailable, FailureKind::UsageUnavailable] {
        let mut settled = failed(ANTIGRAVITY, kind);
        if let Some(failure) = &mut settled.failure {
            failure.unavailable = true;
        }
        assert!(!offers_refresh(&settled, now()), "{kind:?}");
        assert!(
            offers_refresh(&failed(ANTIGRAVITY, kind), now()),
            "{kind:?}"
        );
    }
    let signed_out = with_failure(
        read(COPILOT, 100, Some(60)),
        FailureKind::MissingCredentials,
    );
    assert!(!offers_refresh(&signed_out, now()));
}

#[test]
fn a_lapsed_sign_in_of_grok_or_kimi_offers_a_refresh() {
    for agent in ["grok", "kimi"] {
        assert!(
            offers_refresh(&failed(agent, FailureKind::DelegatedRefresh), now()),
            "{agent}"
        );
    }
}
