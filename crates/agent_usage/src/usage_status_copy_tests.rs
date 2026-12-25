use project::{
    ANTIGRAVITY_AGENT_ID as ANTIGRAVITY, CLAUDE_CODE_AGENT_ID as CLAUDE, CODEX_AGENT_ID as CODEX,
    COPILOT_AGENT_ID as COPILOT, CURSOR_AGENT_ID as CURSOR, GEMINI_AGENT_ID as GEMINI,
    OPENCODE_AGENT_ID as OPENCODE,
};

use super::*;
use crate::FailureKind::{self, *};
use crate::usage_status_copy::StatusTone::{Alert, Calm, Notice};

const RAW: &str = "the usage endpoint answered 503";

fn copy(agent: &str, kind: FailureKind) -> StatusCopy {
    status_copy(agent, &Failure::new(kind, RAW))
}

#[track_caller]
fn row(agent: &str, kind: FailureKind, label: &str, detail: &str, tone: StatusTone) {
    let copy = copy(agent, kind);
    assert_eq!(
        (copy.label.as_str(), copy.detail.as_str(), copy.tone),
        (label, detail, tone),
        "{agent} {kind:?}"
    );
}

#[test]
fn claude_s_rows() {
    let unavailable = "Claude usage is unavailable right now.";
    row(
        CLAUDE,
        Deferred,
        "Waiting for Claude session",
        "Claude usage will refresh after the live Claude terminal rotates its credentials.",
        Notice,
    );
    row(
        CLAUDE,
        StaleToken,
        "Updates when Claude runs",
        "Claude usage updates the next time Claude runs.",
        Calm,
    );
    row(
        CLAUDE,
        DelegatedRefresh,
        "Refreshing sign-in",
        "Claude sign-in is being refreshed. Agent sessions may still be signed in.",
        Notice,
    );
    row(
        CLAUDE,
        KeychainUnavailable,
        "Sign-in unavailable",
        "Claude sign-in credentials could not be read.",
        Alert,
    );
    row(
        CLAUDE,
        CliUnavailable,
        "Usage unavailable",
        unavailable,
        Notice,
    );
    row(
        CLAUDE,
        UsageUnavailable,
        "Usage unavailable",
        unavailable,
        Notice,
    );
    row(CLAUDE, Server, "Refresh failed", unavailable, Alert);
    row(CLAUDE, Parse, "Refresh failed", unavailable, Alert);
    row(
        CLAUDE,
        MissingCredentials,
        "Sign in again",
        "This account needs you to sign in again.",
        Alert,
    );
    row(
        CLAUDE,
        Network,
        "Network issue",
        "Claude usage could not be refreshed because the network request failed.",
        Alert,
    );
    row(CLAUDE, MissingScope, "Refresh failed", RAW, Alert);
    row(CLAUDE, NoSubscription, "No subscription", RAW, Notice);
    row(CLAUDE, RateLimited, "Limited", RAW, Alert);
    row(CLAUDE, Unknown, "Refresh failed", RAW, Alert);
}

#[test]
fn codex_s_rows() {
    row(
        CODEX,
        UsageUnavailable,
        "Usage unavailable",
        "Usage unavailable",
        Notice,
    );
    row(
        CODEX,
        DelegatedRefresh,
        "Updates when Codex runs",
        "Codex usage updates the next time Codex runs.",
        Calm,
    );
    row(CODEX, StaleToken, "Signed out", "Signed out", Alert);
    row(CODEX, Network, "Network issue", RAW, Alert);
    row(CODEX, RateLimited, "Limited", RAW, Alert);
    row(CODEX, CliUnavailable, "Refresh failed", RAW, Alert);
    row(CODEX, MissingCredentials, "Refresh failed", RAW, Alert);
    row(CODEX, KeychainUnavailable, "Refresh failed", RAW, Alert);
}

#[test]
fn the_other_agents_rows() {
    for agent in [COPILOT, ANTIGRAVITY, CURSOR, GEMINI, OPENCODE] {
        row(agent, Network, "Network issue", RAW, Alert);
        row(agent, RateLimited, "Limited", RAW, Alert);
        row(agent, NoSubscription, "No subscription", RAW, Notice);
        row(agent, Server, "Refresh failed", RAW, Alert);
        row(agent, MissingCredentials, "Refresh failed", RAW, Alert);
        row(agent, UsageUnavailable, "Refresh failed", RAW, Alert);
        row(agent, CliUnavailable, "Refresh failed", RAW, Alert);
        if agent != GEMINI {
            row(agent, DelegatedRefresh, "Refresh failed", RAW, Alert);
        }
    }
    row(
        GEMINI,
        DelegatedRefresh,
        "Updates when Gemini runs",
        "Gemini usage updates the next time Gemini CLI runs.",
        Calm,
    );
    let instruction = "Cursor Agent keeps its sign-in in the keychain; turn on \
                       Cursor Usage From Keychain to read it";
    let locked_away = status_copy(CURSOR, &Failure::new(NeedsPermission, instruction));
    assert_eq!(
        (
            locked_away.label.as_str(),
            locked_away.detail.as_str(),
            locked_away.tone
        ),
        ("Keychain access is off", instruction, Notice)
    );
    row(
        CURSOR,
        StaleToken,
        "Sign-in expired",
        "Run cursor-agent login in a terminal on the computer running Zode, then retry usage.",
        Alert,
    );
    row(GEMINI, StaleToken, "Refresh failed", RAW, Alert);
}

#[test]
fn a_message_about_the_sign_in_is_softened_for_the_detail() {
    for message in [
        "invalid credentials",
        "OAuth access token expired",
        "the token could not be refreshed",
        "credentials file is missing",
        "auth tokens are missing",
        "Unauthorized",
        "please sign in again",
        "not logged in",
        "run `copilot login`",
    ] {
        let copy = status_copy(COPILOT, &Failure::new(Unknown, message));
        assert_eq!(
            copy.detail.as_str(),
            "Copilot usage could not be refreshed. Agent sessions may still be signed in.",
            "{message}"
        );
    }
    for message in [RAW, "the design in the reply changed", "a catalogue error"] {
        let copy = status_copy(COPILOT, &Failure::new(Unknown, message));
        assert_eq!(copy.detail.as_str(), message);
    }
}

#[test]
fn an_unnamed_failure_that_speaks_of_rate_limits_reads_limited() {
    let limited = status_copy(COPILOT, &Failure::new(Unknown, "Rate limit reached"));
    assert_eq!(limited.label.as_str(), "Limited");
    let unread = status_copy(
        COPILOT,
        &Failure::new(Unknown, "authentication required to read rate limits"),
    );
    assert_eq!(unread.label.as_str(), "Refresh failed");
    let named = status_copy(COPILOT, &Failure::new(Server, "rate limit service down"));
    assert_eq!(named.label.as_str(), "Refresh failed");
}

#[test]
fn a_failure_with_nothing_to_say_still_has_a_detail() {
    let copy = status_copy(COPILOT, &Failure::new(Unknown, ""));
    assert_eq!(copy.detail.as_str(), "Unable to fetch usage");
}

#[test]
fn a_remote_host_is_named_in_the_detail_and_never_in_the_label() {
    let failure = Failure::new(MissingCredentials, RAW).on_host(Some("Ubuntu-22.04"));
    let copy = status_copy(CLAUDE, &failure);
    assert_eq!(copy.label.as_str(), "Sign in again");
    assert_eq!(
        copy.detail.as_str(),
        "This account needs you to sign in again. (on Ubuntu-22.04)"
    );
}

#[test]
fn what_zode_says_of_its_own_doing_is_said_as_it_is() {
    for statement in [
        SWITCHED_OFF,
        FROM_LAST_SESSION,
        ACCOUNT_IN_USE_CHANGED,
        SIGN_IN_CHANGED,
    ] {
        for kind in [Deferred, UsageUnavailable] {
            let copy = status_copy(CLAUDE, &Failure::new(kind, statement));
            assert_eq!(copy.label.as_str(), statement);
            assert_eq!(copy.detail.as_str(), statement);
            assert_eq!(copy.tone, Notice);
        }
    }
}

#[test]
fn a_refused_key_or_cookie_says_where_to_replace_it() {
    row(
        "deepseek",
        StaleToken,
        "Sign-in expired",
        "DeepSeek API key was rejected. Replace it in Settings.",
        Alert,
    );
    // MiniMax's own words say which of the two it refused.
    for said in [
        "MiniMax API key expired. Replace it in Settings.",
        "MiniMax session cookie expired. Replace it in Settings.",
    ] {
        let copy = status_copy("minimax", &Failure::new(StaleToken, said));
        assert_eq!(
            (copy.label.as_str(), copy.detail.as_str()),
            ("Sign-in expired", said)
        );
    }
}

/// The reader says whether it was the key or the cookie, and what to do.
#[test]
fn opencode_s_refusals_are_shown_in_their_own_words() {
    for said in [
        "The OpenCode Go API key was rejected. Run /connect in OpenCode, or replace the key in \
         Settings.",
        "Usage fetch failed (401) — paste the full Cookie header including \
         __Host-console_session (auth alone is not enough)",
        "Workspaces fetch failed (403)",
    ] {
        let copy = status_copy(OPENCODE, &Failure::new(StaleToken, said));
        assert_eq!(copy.detail.as_str(), said);
    }
}

#[test]
fn a_lapsed_sign_in_says_which_cli_to_run() {
    row(
        "grok",
        DelegatedRefresh,
        "Run Grok to refresh",
        "Run grok in a terminal on the computer running Zode and wait for it to start. If \
         prompted, complete sign-in, then retry usage. You do not need to send a chat message.",
        Alert,
    );
    row(
        "kimi",
        DelegatedRefresh,
        "Run Kimi to refresh",
        "Kimi session expired — run kimi on the computer running Zode, then retry usage.",
        Alert,
    );
    row(
        "mistral-vibe",
        DelegatedRefresh,
        "Run Vibe to refresh",
        "Run vibe in a terminal on the computer running Zode and wait for it to start, then \
         retry usage.",
        Alert,
    );
}
