//! Codex's usage endpoint, asked with the token `codex` signed in with when the
//! app-server cannot answer. Ported from Orca's
//! `codex-backend-usage-client.ts` (MIT).

use i18n::{mark, tr_message};
use std::{sync::Arc, time::Duration};

use chrono::Utc;
use futures::AsyncReadExt as _;
use gpui::BackgroundExecutor;
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request,
    http::{HeaderName, HeaderValue},
};
use serde::Deserialize;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind,
    codex_auth::Tokens,
    codex_guard::CodexGuard,
    codex_resets,
    codex_windows::{self, Answer, Raw},
    retry_after, usage_http,
    usage_resets::ResetCredits,
};

/// The only address the token is ever sent to.
pub(crate) const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

/// Where the reset credits are, for a reply about the usage that leaves them
/// out.
pub(crate) const RESETS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REPLY_BYTES: u64 = 1024 * 1024;

const EXPIRED: &str = mark("Codex access token expired; usage updates the next time Codex runs");
const REFUSED: &str = "GET https://chatgpt.com/backend-api/wham/usage failed: 401 Unauthorized";

/// What asking the endpoint takes.
pub(crate) struct Backend {
    pub(crate) http_client: Arc<dyn HttpClient>,
    pub(crate) executor: BackgroundExecutor,
    pub(crate) guard: CodexGuard,
}

fn failed(kind: FailureKind, message: &'static str) -> Failure {
    Failure::new(kind, message)
}

/// What is said of a lapsed token that only Codex itself can renew.
pub(crate) fn waiting_for_codex() -> Failure {
    failed(FailureKind::DelegatedRefresh, EXPIRED)
}

/// The refusal of a 401: a token that has run out is Codex's to renew.
fn refused(tokens: &Tokens) -> Failure {
    if tokens
        .expires_at
        .is_some_and(|expires_at| expires_at <= Utc::now())
    {
        failed(FailureKind::DelegatedRefresh, EXPIRED)
    } else {
        failed(FailureKind::StaleToken, REFUSED)
    }
}

fn sensitive(value: &str) -> Result<HeaderValue, Failure> {
    let mut header = HeaderValue::from_str(value).map_err(|_| {
        failed(
            FailureKind::Unknown,
            mark("the Codex sign-in is not a valid header"),
        )
    })?;
    // Keeps it out of any header dump the HTTP layer logs.
    header.set_sensitive(true);
    Ok(header)
}

/// The headers of every request made with `tokens`, `None` where one cannot be.
pub(crate) fn headers(tokens: &Tokens) -> Option<Vec<(HeaderName, HeaderValue)>> {
    let bearer = Zeroizing::new(format!("Bearer {}", tokens.access_token.as_str()));
    let mut headers = vec![
        (
            HeaderName::from_static("authorization"),
            sensitive(&bearer).ok()?,
        ),
        (
            HeaderName::from_static("openai-beta"),
            HeaderValue::from_static("codex-1"),
        ),
        (
            HeaderName::from_static("originator"),
            HeaderValue::from_static("zode"),
        ),
    ];
    if let Some(account_id) = &tokens.account_id {
        headers.push((
            HeaderName::from_static("chatgpt-account-id"),
            sensitive(account_id).ok()?,
        ));
    }
    Some(headers)
}

fn request(tokens: &Tokens) -> Result<Request<AsyncBody>, Failure> {
    let bearer = Zeroizing::new(format!("Bearer {}", tokens.access_token.as_str()));
    let mut builder = Request::builder()
        .uri(USAGE_URL)
        // A redirect would carry the token somewhere else.
        .follow_redirects(RedirectPolicy::NoFollow)
        .header("Authorization", sensitive(&bearer)?)
        .header("User-Agent", "Zode")
        .header("OpenAI-Beta", "codex-1")
        .header("originator", "zode");
    if let Some(account_id) = &tokens.account_id {
        builder = builder.header("ChatGPT-Account-Id", sensitive(account_id)?);
    }
    builder.body(AsyncBody::default()).map_err(|_| {
        failed(
            FailureKind::Unknown,
            mark("the usage request could not be built"),
        )
    })
}

/// The reply's numbers. One with no `plan_type` is not a usage reply.
pub(crate) fn parse(body: &str) -> Result<Answer, Failure> {
    #[derive(Deserialize)]
    struct Reply {
        plan_type: Option<Value>,
        rate_limit: Option<Value>,
        spend_control: Option<Value>,
        credits: Option<Value>,
        rate_limit_reset_credits: Option<Value>,
    }
    let unreadable = || {
        failed(
            FailureKind::Parse,
            mark("the usage reply could not be read"),
        )
    };
    let reply: Reply = serde_json::from_str(body).map_err(|_| unreadable())?;
    if !reply.plan_type.as_ref().is_some_and(Value::is_string) {
        return Err(unreadable());
    }

    let window = |name: &str| -> Option<Raw> {
        let window = reply.rate_limit.as_ref()?.get(name)?;
        Some(Raw {
            used_percent: window.get("used_percent")?.as_f64()?,
            minutes: window
                .get("limit_window_seconds")
                .and_then(Value::as_f64)
                .and_then(codex_windows::count)
                .map(|seconds| seconds.div_ceil(60)),
            resets_at: window
                .get("reset_at")
                .and_then(Value::as_f64)
                .and_then(codex_windows::unix_seconds),
        })
    };
    let (session, weekly) =
        codex_windows::windows(window("primary_window"), window("secondary_window"), None);
    let monthly = reply
        .spend_control
        .as_ref()
        .filter(|_| session.is_none() && weekly.is_none())
        .and_then(|spend| {
            let limit = spend.get("individual_limit")?;
            codex_windows::monthly(
                limit.get("remaining_percent")?.as_f64(),
                limit
                    .get("reset_at")
                    .and_then(Value::as_f64)
                    .and_then(codex_windows::unix_seconds),
                None,
            )
        });
    let credits = reply.credits.as_ref().map(|credits| {
        let flag = |name: &str| credits.get(name).and_then(Value::as_bool);
        codex_windows::credits(
            flag("has_credits") == Some(true),
            flag("unlimited") == Some(true),
            credits.get("balance"),
        )
    });
    Ok(Answer {
        session,
        weekly,
        monthly,
        plan: codex_windows::plan(reply.plan_type.as_ref()),
        credits,
        resets: codex_resets::from_endpoint(reply.rate_limit_reset_credits.as_ref()),
    })
}

impl Backend {
    /// Asks for the usage of the account `tokens` sign into, unless the token
    /// has run out or has been refused too often.
    pub(crate) async fn ask(&self, tokens: &Tokens) -> Result<Answer, Failure> {
        if tokens
            .expires_at
            .is_some_and(|expires_at| expires_at <= Utc::now())
        {
            return Err(failed(FailureKind::DelegatedRefresh, EXPIRED));
        }
        let fingerprint = tokens.fingerprint();
        // Kept to the end of the request, which counts as under way until then.
        let _under_way = match self.guard.admit(fingerprint) {
            Ok(under_way) => under_way,
            Err(Some(401)) => return Err(refused(tokens)),
            Err(_) => {
                return Err(failed(
                    FailureKind::Unknown,
                    mark("the Codex usage check is held after repeated refusals"),
                ));
            }
        };
        let deadline = async {
            self.executor.timer(REQUEST_TIMEOUT).await;
            Err(failed(
                FailureKind::Network,
                mark("the usage endpoint did not answer in time"),
            ))
        };
        let answer = smol::future::or(self.send(tokens), deadline).await;
        if let Err(failure) = &answer {
            log::debug!("codex usage: the endpoint gave no reading: {failure:?}");
        }
        answer
    }

    /// The reset credits of the account `tokens` sign into, which uses none.
    pub(crate) async fn ask_resets(&self, tokens: &Tokens) -> Option<ResetCredits> {
        if tokens
            .expires_at
            .is_some_and(|expires_at| expires_at <= Utc::now())
        {
            return None;
        }
        let fingerprint = tokens.fingerprint();
        let _under_way = self.guard.admit(fingerprint).ok()?;
        let reply = usage_http::get(
            &self.http_client,
            &self.executor,
            RESETS_URL,
            headers(tokens)?,
            MAX_REPLY_BYTES as usize,
            REQUEST_TIMEOUT,
        )
        .await;
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                log::debug!("codex usage: the reset credits could not be read: {error:?}");
                return None;
            }
        };
        match reply.status.as_u16() {
            200..=299 => self.guard.answered(fingerprint),
            status @ (401 | 403) => {
                self.guard.refused(fingerprint, status);
                return None;
            }
            _ => return None,
        }
        codex_resets::from_endpoint(Some(&serde_json::from_slice(&reply.body).ok()?))
    }

    async fn send(&self, tokens: &Tokens) -> Result<Answer, Failure> {
        // The error's own words are dropped: they are the transport's to
        // choose, and this request carries the token.
        let mut response = self
            .http_client
            .send(request(tokens)?)
            .await
            .map_err(|_| failed(FailureKind::Network, mark("Codex usage request failed")))?;
        let status = response.status().as_u16();
        let fingerprint = tokens.fingerprint();
        match status {
            200..=299 => self.guard.answered(fingerprint),
            401 | 403 => self.guard.refused(fingerprint, status),
            _ => {}
        }
        // The body of a refusal is never read: it can echo the token.
        match status {
            200..=299 => {}
            401 => return Err(refused(tokens)),
            429 => {
                let now = Utc::now();
                let wait = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| retry_after::parse(value, now));
                return Err(failed(
                    FailureKind::RateLimited,
                    mark("Codex usage is temporarily rate limited."),
                )
                .retry_after(wait, now));
            }
            _ => {
                let kind = if status >= 500 {
                    FailureKind::Server
                } else {
                    FailureKind::Unknown
                };
                return Err(Failure::new(
                    kind,
                    tr_message!("the usage endpoint answered {status}", status),
                ));
            }
        }
        let mut body = String::new();
        response
            .body_mut()
            .take(MAX_REPLY_BYTES + 1)
            .read_to_string(&mut body)
            .await
            .map_err(|_| {
                failed(
                    FailureKind::Network,
                    mark("the usage reply could not be read"),
                )
            })?;
        if body.len() as u64 > MAX_REPLY_BYTES {
            return Err(failed(
                FailureKind::Parse,
                mark("the usage reply is too large"),
            ));
        }
        parse(&body)
    }
}

#[cfg(test)]
#[path = "codex_backend_tests.rs"]
pub(crate) mod tests;
