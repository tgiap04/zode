//! The words for a failed read: one table, so that the bar, the panel and the
//! detail say the same thing. Ported from Orca's `usage-error-copy.ts` (MIT),
//! for the agents Zode reads.

use gpui::SharedString;
use i18n::{mark, t, tr};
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
pub(crate) const SWITCHED_OFF: &str = mark("switched off in status bar settings");
pub(crate) const FROM_LAST_SESSION: &str = mark("from last session");
pub(crate) const ACCOUNT_IN_USE_CHANGED: &str = mark("another account is in use now");
pub(crate) const SIGN_IN_CHANGED: &str = mark("another account is signed in now");

pub fn status_copy(agent: &str, failure: &Failure) -> StatusCopy {
    if [
        SWITCHED_OFF,
        FROM_LAST_SESSION,
        ACCOUNT_IN_USE_CHANGED,
        SIGN_IN_CHANGED,
    ]
    .contains(&failure.message.as_str())
    {
        let message = SharedString::from(failure.message.shown().to_string());
        return StatusCopy {
            label: message.clone(),
            detail: message,
            tone: StatusTone::Notice,
        };
    }
    let label = label(agent, failure);
    let mut detail = detail(agent, failure, label);
    if let Some(host) = &failure.host {
        detail = tr!("{detail} (on {host})", detail, host).into();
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
        (_, kind) if failure.unavailable && kind != MissingCredentials => t("Usage unavailable"),
        (CODEX, UsageUnavailable) => t("Usage unavailable"),
        (CODEX, DelegatedRefresh) => t("Updates when Codex runs"),
        (CLAUDE, Deferred) => t("Waiting for Claude session"),
        (CLAUDE, StaleToken) => t("Updates when Claude runs"),
        (CLAUDE, DelegatedRefresh) => t("Refreshing sign-in"),
        (CLAUDE, KeychainUnavailable) => t("Sign-in unavailable"),
        (CLAUDE, CliUnavailable | UsageUnavailable) => t("Usage unavailable"),
        (CLAUDE, MissingCredentials) => t("Sign in again"),
        (GEMINI, DelegatedRefresh) => t("Updates when Gemini runs"),
        (GROK_AGENT_ID, DelegatedRefresh) => t("Run Grok to refresh"),
        (KIMI_AGENT_ID, DelegatedRefresh) => t("Run Kimi to refresh"),
        (MISTRAL_VIBE_AGENT_ID, DelegatedRefresh) => t("Run Vibe to refresh"),
        (_, NeedsPermission) => t("Keychain access is off"),
        (_, Network) => t("Network issue"),
        (CODEX, StaleToken) => t("Signed out"),
        (CURSOR | DEEPSEEK_AGENT_ID | MINIMAX_AGENT_ID, StaleToken) => t("Sign-in expired"),
        (_, NoSubscription) => t("No subscription"),
        _ if is_rate_limit(failure) => t("Limited"),
        _ => t("Refresh failed"),
    }
}

fn detail(agent: &str, failure: &Failure, label: &'static str) -> SharedString {
    use FailureKind::*;
    if failure.message.is_empty() {
        return t("Unable to fetch usage").into();
    }
    // A settled answer carries its own reason. Codex's is the app-server's raw
    // words, which the label says better.
    if failure.unavailable && (agent, failure.kind) != (CODEX, UsageUnavailable) {
        return failure.message.shown().to_string().into();
    }
    let fixed = match (agent, failure.kind) {
        (CODEX, DelegatedRefresh) => t("Codex usage updates the next time Codex runs."),
        (GEMINI, DelegatedRefresh) => t("Gemini usage updates the next time Gemini CLI runs."),
        (GROK_AGENT_ID, DelegatedRefresh) => t(
            "Run grok in a terminal on the computer running Zode and wait for it to start. If \
             prompted, complete sign-in, then retry usage. You do not need to send a chat message.",
        ),
        (KIMI_AGENT_ID, DelegatedRefresh) => {
            t("Kimi session expired — run kimi on the computer running Zode, then retry usage.")
        }
        (MISTRAL_VIBE_AGENT_ID, DelegatedRefresh) => t(
            "Run vibe in a terminal on the computer running Zode and wait for it to start, then \
             retry usage.",
        ),
        (CODEX, StaleToken | UsageUnavailable) => label,
        (DEEPSEEK_AGENT_ID, StaleToken) => {
            t("DeepSeek API key was rejected. Replace it in Settings.")
        }
        // The reader says whether it was the key or the cookie.
        (MINIMAX_AGENT_ID, StaleToken) => return failure.message.shown().to_string().into(),
        (CURSOR, StaleToken) => t(
            "Run cursor-agent login in a terminal on the computer running Zode, then retry usage.",
        ),
        (CLAUDE, Deferred) => {
            t("Claude usage will refresh after the live Claude terminal rotates its credentials.")
        }
        (CLAUDE, StaleToken) => t("Claude usage updates the next time Claude runs."),
        (CLAUDE, DelegatedRefresh) => {
            t("Claude sign-in is being refreshed. Agent sessions may still be signed in.")
        }
        (CLAUDE, Network) => {
            t("Claude usage could not be refreshed because the network request failed.")
        }
        (CLAUDE, KeychainUnavailable) => t("Claude sign-in credentials could not be read."),
        (CLAUDE, MissingCredentials) => t("This account needs you to sign in again."),
        (CLAUDE, Server | Parse | UsageUnavailable | CliUnavailable) => {
            t("Claude usage is unavailable right now.")
        }
        // These name the account's state, which the softer sentence below
        // would bury.
        (CLAUDE, MissingScope) | (_, NoSubscription | NeedsPermission) => {
            return failure.message.shown().to_string().into();
        }
        _ if is_rate_limit(failure) || !speaks_of_the_sign_in(&failure.message) => {
            return failure.message.shown().to_string().into();
        }
        _ => {
            return tr!(
                "{agent} usage could not be refreshed. Agent sessions may still be signed in.",
                agent = provider_name(agent)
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
