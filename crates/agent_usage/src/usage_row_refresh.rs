//! Which rows offer to read their agent again: only where another read could
//! change what the row says. Ported from Orca's `usage-row-actions.ts` (MIT).

use chrono::{DateTime, Utc};
use project::{
    ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX,
    COPILOT_AGENT_ID as COPILOT, CURSOR_AGENT_ID as CURSOR, OPENCODE_AGENT_ID as OPENCODE,
};

use crate::{
    Failure, FailureKind, SourceState,
    usage_agents::{DEEPSEEK_AGENT_ID, GROK_AGENT_ID, KIMI_AGENT_ID, ZCODE_AGENT_ID},
    usage_roster::is_signed_out,
    usage_status_copy::is_rate_limit,
};

pub(crate) const REFRESHABLE: [&str; 10] = [
    CLAUDE,
    CODEX,
    ANTIGRAVITY,
    COPILOT,
    CURSOR,
    OPENCODE,
    KIMI_AGENT_ID,
    ZCODE_AGENT_ID,
    DEEPSEEK_AGENT_ID,
    GROK_AGENT_ID,
];

/// Whether another read now could end `failure`.
fn is_retryable(agent: &str, failure: &Failure, now: DateTime<Utc>) -> bool {
    use FailureKind::*;
    if failure.kind == Network {
        return true;
    }
    if is_rate_limit(failure) {
        return failure.retry_at.is_some_and(|at| at <= now);
    }
    !matches!(
        (agent, failure.kind),
        (
            CLAUDE,
            Deferred
                | StaleToken
                | DelegatedRefresh
                | KeychainUnavailable
                | CliUnavailable
                | UsageUnavailable
        ) | (CURSOR | DEEPSEEK_AGENT_ID, StaleToken)
            | (_, NoSubscription | NeedsPermission)
    )
}

pub(crate) fn offers_refresh(source: &SourceState, now: DateTime<Utc>) -> bool {
    use FailureKind::*;
    let agent = source.agent.as_ref();
    let failure = source.failure.as_ref();
    let idle = source.fetched_at.is_none() && source.reported_at.is_none() && failure.is_none();
    let ruled_out = failure.is_some_and(|failure| {
        is_signed_out(failure)
            // Codex is signed out, waiting for Codex, or has no usage to read.
            || (agent == CODEX
                && matches!(
                    failure.kind,
                    StaleToken | DelegatedRefresh | UsageUnavailable
                ))
            // Nothing is to be had, as with a CLI that is not installed.
            || failure.unavailable
    });
    if !REFRESHABLE.contains(&agent) || idle || ruled_out {
        return false;
    }
    let lapsed = source.windows.iter().any(|window| {
        window.is_spent() || (window.percent > 0 && window.resets_at.is_some_and(|at| at <= now))
    });
    lapsed || failure.is_some_and(|failure| is_retryable(agent, failure, now))
}

#[cfg(test)]
#[path = "usage_row_refresh_tests.rs"]
mod tests;
