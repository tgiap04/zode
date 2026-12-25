//! The words for a failed read: one table, so that the bar, the panel and the
//! detail say the same thing. Ported from Orca's `usage-error-copy.ts` (MIT),
//! for the agents Zode reads.

use gpui::SharedString;
use project::{
    CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX, CURSOR_AGENT_ID as CURSOR,
    GEMINI_AGENT_ID as GEMINI,
};

use crate::{
    Failure, FailureKind,
    usage_agents::{
        DEEPSEEK_AGENT_ID, GROK_AGENT_ID, KIMI_AGENT_ID, LocalAgent, MINIMAX_AGENT_ID,
        MISTRAL_VIBE_AGENT_ID,
    },
    usage_failure_words::{says, speaks_of_the_sign_in},
};

/// How loudly a failure is shown: something that sorts itself out, something
/// with no numbers to be had, or something wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Calm,
    Notice,
    Alert,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusCopy {
    /// Short enough to stand beside an agent's name.
    pub label: SharedString,
    pub detail: SharedString,
    pub tone: StatusTone,
}

// What Zode says of its own doing rather than of a provider's answer. A failure
// carrying one of these is shown as it is.
pub(crate) const SWITCHED_OFF: &str = "switched off in status bar settings";
pub(crate) const FROM_LAST_SESSION: &str = "from last session";
pub(crate) const ACCOUNT_IN_USE_CHANGED: &str = "another account is in use now";
pub(crate) const SIGN_IN_CHANGED: &str = "another account is signed in now";

pub fn status_copy(agent: &str, failure: &Failure) -> StatusCopy {
    if [
        SWITCHED_OFF,
        FROM_LAST_SESSION,
        ACCOUNT_IN_USE_CHANGED,
        SIGN_IN_CHANGED,
    ]
    .contains(&failure.message.as_str())
    {
        return StatusCopy {
            label: failure.message.clone(),
            detail: failure.message.clone(),
            tone: StatusTone::Notice,
        };
    }
    let label = label(agent, failure);
    let mut detail = detail(agent, failure, label);
    if let Some(host) = &failure.host {
        detail = format!("{detail} (on {host})").into();
    }
    StatusCopy {
        label: label.into(),
        detail,
        tone: tone(agent, failure),
    }
}

fn label(agent: &str, failure: &Failure) -> &'static str {
    use FailureKind::*;
    match (agent, failure.kind) {
        // A sign-in that is missing says so itself.
        (_, kind) if failure.unavailable && kind != MissingCredentials => "Usage unavailable",
        (CODEX, UsageUnavailable) => "Usage unavailable",
        (CODEX, DelegatedRefresh) => "Updates when Codex runs",
        (CLAUDE, Deferred) => "Waiting for Claude session",
        (CLAUDE, StaleToken) => "Updates when Claude runs",
        (CLAUDE, DelegatedRefresh) => "Refreshing sign-in",
        (CLAUDE, KeychainUnavailable) => "Sign-in unavailable",
        (CLAUDE, CliUnavailable | UsageUnavailable) => "Usage unavailable",
        (CLAUDE, MissingCredentials) => "Sign in again",
        (GEMINI, DelegatedRefresh) => "Updates when Gemini runs",
        (GROK_AGENT_ID, DelegatedRefresh) => "Run Grok to refresh",
        (KIMI_AGENT_ID, DelegatedRefresh) => "Run Kimi to refresh",
        (MISTRAL_VIBE_AGENT_ID, DelegatedRefresh) => "Run Vibe to refresh",
        (_, NeedsPermission) => "Keychain access is off",
        (_, Network) => "Network issue",
        (CODEX, StaleToken) => "Signed out",
        (CURSOR | DEEPSEEK_AGENT_ID | MINIMAX_AGENT_ID, StaleToken) => "Sign-in expired",
        (_, NoSubscription) => "No subscription",
        _ if is_rate_limit(failure) => "Limited",
        _ => "Refresh failed",
    }
}

fn detail(agent: &str, failure: &Failure, label: &'static str) -> SharedString {
    use FailureKind::*;
    if failure.message.is_empty() {
        return "Unable to fetch usage".into();
    }
    // A settled answer carries its own reason. Codex's is the app-server's raw
    // words, which the label says better.
    if failure.unavailable && (agent, failure.kind) != (CODEX, UsageUnavailable) {
        return failure.message.clone();
    }
    let fixed = match (agent, failure.kind) {
        (CODEX, DelegatedRefresh) => "Codex usage updates the next time Codex runs.",
        (GEMINI, DelegatedRefresh) => "Gemini usage updates the next time Gemini CLI runs.",
        (GROK_AGENT_ID, DelegatedRefresh) => {
            "Run grok in a terminal on the computer running Zode and wait for it to start. If \
             prompted, complete sign-in, then retry usage. You do not need to send a chat message."
        }
        (KIMI_AGENT_ID, DelegatedRefresh) => {
            "Kimi session expired — run kimi on the computer running Zode, then retry usage."
        }
        (MISTRAL_VIBE_AGENT_ID, DelegatedRefresh) => {
            "Run vibe in a terminal on the computer running Zode and wait for it to start, then \
             retry usage."
        }
        (CODEX, StaleToken | UsageUnavailable) => label,
        (DEEPSEEK_AGENT_ID, StaleToken) => "DeepSeek API key was rejected. Replace it in Settings.",
        // The reader says whether it was the key or the cookie.
        (MINIMAX_AGENT_ID, StaleToken) => return failure.message.clone(),
        (CURSOR, StaleToken) => {
            "Run cursor-agent login in a terminal on the computer running Zode, then retry usage."
        }
        (CLAUDE, Deferred) => {
            "Claude usage will refresh after the live Claude terminal rotates its credentials."
        }
        (CLAUDE, StaleToken) => "Claude usage updates the next time Claude runs.",
        (CLAUDE, DelegatedRefresh) => {
            "Claude sign-in is being refreshed. Agent sessions may still be signed in."
        }
        (CLAUDE, Network) => {
            "Claude usage could not be refreshed because the network request failed."
        }
        (CLAUDE, KeychainUnavailable) => "Claude sign-in credentials could not be read.",
        (CLAUDE, MissingCredentials) => "This account needs you to sign in again.",
        (CLAUDE, Server | Parse | UsageUnavailable | CliUnavailable) => {
            "Claude usage is unavailable right now."
        }
        // These name the account's state, which the softer sentence below
        // would bury.
        (CLAUDE, MissingScope) | (_, NoSubscription | NeedsPermission) => {
            return failure.message.clone();
        }
        _ if is_rate_limit(failure) || !speaks_of_the_sign_in(&failure.message) => {
            return failure.message.clone();
        }
        _ => {
            return format!(
                "{} usage could not be refreshed. Agent sessions may still be signed in.",
                provider_name(agent)
            )
            .into();
        }
    };
    fixed.into()
}

fn tone(agent: &str, failure: &Failure) -> StatusTone {
    use FailureKind::*;
    if failure.unavailable {
        return StatusTone::Notice;
    }
    match (agent, failure.kind) {
        (CLAUDE, StaleToken) | (CODEX | GEMINI, DelegatedRefresh) => StatusTone::Calm,
        (_, NoSubscription | NeedsPermission)
        | (CODEX, UsageUnavailable)
        | (CLAUDE, CliUnavailable | UsageUnavailable | Deferred | DelegatedRefresh) => {
            StatusTone::Notice
        }
        _ => StatusTone::Alert,
    }
}

pub(crate) fn provider_name(agent: &str) -> &str {
    match agent {
        CLAUDE => "Claude",
        CODEX => "Codex",
        other => LocalAgent::named(other).map_or(other, |agent| agent.row().name),
    }
}

/// A named kind outranks the wording, which may only name the unread limits.
pub(crate) fn is_rate_limit(failure: &Failure) -> bool {
    match failure.kind {
        FailureKind::RateLimited => true,
        FailureKind::Unknown => {
            let message = failure.message.to_lowercase();
            !says(&message, "authentication required")
                && ["rate limit", "rate-limit", "ratelimit"]
                    .iter()
                    .any(|stem| {
                        ["", "s", "ed"]
                            .iter()
                            .any(|ending| says(&message, &format!("{stem}{ending}")))
                    })
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "usage_status_copy_tests.rs"]
mod tests;
