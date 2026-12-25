//! The two requests about Claude's reset grants: which there are, and using
//! one. Ported from Orca's `claude-reset-grants.ts` and
//! `claude-reset-grant-client.ts` (MIT).

use std::{sync::Arc, time::Duration};

use chrono::Utc;
use gpui::BackgroundExecutor;
use http_client::{
    HttpClient,
    http::{HeaderName, HeaderValue},
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    claude::OAUTH_BETA,
    claude_resets::{self, ClaudeResets},
    reset_outcome::ResetOutcome,
    retry_after,
    usage_http::{self, NoReply, Reply, secret_header},
};

const GRANTS_URL: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1";
const PROGRAM: &str = "cedar_ember";
/// Short of what a whole read gets, so that grants that do not come cost only
/// themselves.
const GRANTS_TIMEOUT: Duration = Duration::from_secs(10);
const REDEEM_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_REPLY_BYTES: usize = 1024 * 1024;

/// Who a request is made as.
pub(crate) struct Caller<'a> {
    pub(crate) http_client: &'a Arc<dyn HttpClient>,
    pub(crate) executor: &'a BackgroundExecutor,
    pub(crate) token: &'a str,
    /// See [`crate::claude_version`].
    pub(crate) user_agent: &'a str,
}

impl Caller<'_> {
    /// `None` where the token or the version cannot go into one.
    fn headers(&self) -> Option<Vec<(HeaderName, HeaderValue)>> {
        let bearer = Zeroizing::new(format!("Bearer {}", self.token));
        Some(vec![
            (
                HeaderName::from_static("authorization"),
                secret_header(&bearer)?,
            ),
            (
                HeaderName::from_static("accept"),
                HeaderValue::from_static("application/json"),
            ),
            (
                HeaderName::from_static("anthropic-beta"),
                HeaderValue::from_static(OAUTH_BETA),
            ),
            (
                HeaderName::from_static("user-agent"),
                HeaderValue::from_str(self.user_agent).ok()?,
            ),
        ])
    }
}

pub(crate) enum Grants {
    Read(ClaudeResets),
    RateLimited(Option<Duration>),
    /// Refused in a way that asking again with this token does not change.
    Refused,
    /// No answer, or none that says whether there are any.
    Unknown,
}

fn wait(reply: &Reply) -> Option<Duration> {
    retry_after::parse(reply.retry_after.as_deref()?, Utc::now())
}

/// Which grants the account holds. Nothing of the account is changed by it.
pub(crate) async fn grants(caller: Caller<'_>) -> Grants {
    let Some(headers) = caller.headers() else {
        return Grants::Unknown;
    };
    let reply = usage_http::get(
        caller.http_client,
        caller.executor,
        GRANTS_URL,
        headers,
        MAX_REPLY_BYTES,
        GRANTS_TIMEOUT,
    )
    .await;
    let reply = match reply {
        Ok(reply) => reply,
        Err(error) => {
            log::debug!("claude usage: the resets could not be read: {error:?}");
            return Grants::Unknown;
        }
    };
    match reply.status.as_u16() {
        200..=299 => {}
        429 => return Grants::RateLimited(wait(&reply)),
        400 | 401 | 403 => return Grants::Refused,
        status => {
            log::debug!("claude usage: asking for the resets was answered {status}");
            return Grants::Unknown;
        }
    }
    let Ok(body) = serde_json::from_slice::<Value>(&reply.body) else {
        return Grants::Unknown;
    };
    let now = Utc::now();
    match claude_resets::parse(&body, now) {
        Some(resets) => Grants::Read(resets),
        None if claude_resets::says_none_is_held(&body, now) => {
            Grants::Read(ClaudeResets::none_held())
        }
        None => Grants::Unknown,
    }
}

/// Whether `organization` may go into an address.
pub(crate) fn is_organization(organization: &str) -> bool {
    (1..=128).contains(&organization.len())
        && organization
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// A use of one grant, ready to be sent.
pub(crate) struct Redeem {
    url: String,
    headers: Vec<(HeaderName, HeaderValue)>,
}

/// `None` where something in it could not be sent, found out before anything
/// is written down.
pub(crate) fn redeem(caller: &Caller<'_>, organization: &str) -> Option<Redeem> {
    if !is_organization(organization) {
        return None;
    }
    Some(Redeem {
        url: format!(
            "https://api.anthropic.com/api/organizations/{organization}/reset_rate_limits"
        ),
        headers: caller.headers()?,
    })
}

impl Redeem {
    /// Uses `grant`: this spends a reset of the account. `request_id` is the
    /// one its attempt is written down under. Beside the outcome, how long the
    /// server says to wait.
    pub(crate) async fn send(
        self,
        http_client: &Arc<dyn HttpClient>,
        executor: &BackgroundExecutor,
        grant: &str,
        request_id: &str,
    ) -> (ResetOutcome, Option<Duration>) {
        let body = json!({ "program": PROGRAM, "grant_id": grant, "request_id": request_id });
        let reply = usage_http::post_json(
            http_client,
            executor,
            &self.url,
            self.headers,
            &body,
            MAX_REPLY_BYTES,
            REDEEM_TIMEOUT,
        )
        .await;
        let wait = reply.as_ref().ok().and_then(wait);
        let outcome = outcome_of(reply, |body| outcome(&body));
        if outcome != ResetOutcome::Reset {
            log::warn!("claude usage: the reset ended as {outcome:?}");
        }
        (outcome, wait)
    }
}

/// What came of a request that uses a reset, for either provider. Only a reply
/// that says so counts as refused: a server that broke, and a reply that did
/// not come or cannot be read, leave it open.
pub(crate) fn outcome_of(
    reply: Result<Reply, NoReply>,
    read: impl FnOnce(Value) -> ResetOutcome,
) -> ResetOutcome {
    let Ok(reply) = reply else {
        return ResetOutcome::Unconfirmed;
    };
    match reply.status.as_u16() {
        200..=299 => serde_json::from_slice(&reply.body).map_or(ResetOutcome::Unconfirmed, read),
        429 => ResetOutcome::RateLimited,
        401 | 403 => ResetOutcome::SignInRefused,
        // These say when it was asked, or that it is at it: not that it was
        // not done.
        408 | 409 | 425 => ResetOutcome::Unconfirmed,
        400..=499 => ResetOutcome::Failed,
        _ => ResetOutcome::Unconfirmed,
    }
}

fn outcome(reply: &Value) -> ResetOutcome {
    let word = |name: &str| reply.get(name).and_then(Value::as_str);
    match (word("result"), word("reason")) {
        (Some("reset"), _) => ResetOutcome::Reset,
        (Some("already_used"), _) => ResetOutcome::AlreadyUsed,
        (Some("not_limited"), _) => ResetOutcome::NotLimited,
        (Some("cooldown"), _) => ResetOutcome::Cooldown,
        (Some("ineligible"), _) => ResetOutcome::Ineligible,
        (Some("unavailable"), Some("not_next_grant")) => ResetOutcome::NotNext,
        (Some("unavailable"), Some("expired")) => ResetOutcome::Expired,
        (Some("unavailable"), Some("paused" | "unknown_grant")) => ResetOutcome::Unavailable,
        _ => ResetOutcome::Unconfirmed,
    }
}

#[cfg(test)]
#[path = "claude_reset_client_tests.rs"]
mod tests;
