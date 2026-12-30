//! The OpenCode Go plan's quota, from `opencode.ai/zen/go/v1/usage` with a Go
//! key, or from the console with a saved cookie when no key answers.
//!
//! Only users on the Go plan have one. With no key and no cookie anywhere there
//! is no item. Keys and cookies are sent to opencode.ai alone.
//!
//! Ported from Orca's `rate-limits/providers/opencode-go` (MIT).

use i18n::{mark, tr_message};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::{FutureExt as _, future::BoxFuture};
use http_client::http::{HeaderName, HeaderValue};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    Balance, Failure, FailureKind, Outcome, UsageWindow, WindowKind, opencode_go_console,
    opencode_go_keys, retry_after,
    usage_account_key::account_key,
    usage_agents::Reach,
    usage_balance::UnreadBalance,
    usage_http::{self, NoReply, Reply},
    usage_machine::Handed,
    usage_secrets::{API_KEY, COOKIE, Secret},
};

pub(crate) const SECRETS: &[&str] = &[API_KEY, COOKIE];

const USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
/// Larger than any real reply; a body past this is not one.
const MAX_BODY_BYTES: usize = 1_000_000;
/// Over all the tries together.
const DEADLINE: Duration = Duration::from_secs(15);
const ATTEMPTS: u32 = 3;
const BETWEEN_ATTEMPTS: Duration = Duration::from_millis(400);
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const KEY_REFUSED: &str = mark(
    "The OpenCode Go API key was rejected. Run /connect in OpenCode, or \
     replace the key in Settings.",
);
const NO_SUBSCRIPTION: &str = mark(
    "This OpenCode account has no OpenCode Go subscription. Subscribe \
     at opencode.ai to see Go usage.",
);
const UNREAD: &str = mark("Could not parse OpenCode Go usage response");
pub(crate) const UNREACHED: &str = mark("OpenCode Go usage request failed (network error)");

fn window(meter: Option<&Value>, kind: WindowKind) -> Option<UsageWindow> {
    let meter = meter?;
    let percent = meter
        .get("percent")?
        .as_f64()
        .filter(|percent| percent.is_finite())?;
    let resets_at = meter
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    Some(UsageWindow {
        percent: percent.round().clamp(0.0, 100.0) as u8,
        resets_at,
        label: None,
        kind,
        short_of_full: false,
    })
}

/// The windows in a usage reply: the rolling five hours and the week, which
/// every Go reply carries, then the month when it is there.
pub fn parse_usage(body: &str) -> Option<Vec<UsageWindow>> {
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    let reply: Value = serde_json::from_str(body).ok()?;
    let usage = reply.get("usage")?;
    let rolling = window(usage.get("rolling"), WindowKind::Session)?;
    let weekly = window(usage.get("weekly"), WindowKind::Weekly)?;
    let mut windows = vec![rolling, weekly];
    windows.extend(window(usage.get("monthly"), WindowKind::Span(MONTH)));
    Some(windows)
}

/// What a reply means for the display. The body is read for opencode's error
/// name only and never shown: an authenticated endpoint's error body is the
/// kind of text that echoes a credential back.
pub fn outcome_for_reply(status: u16, is_html: bool, body: &str) -> Outcome {
    let failed = |kind, message: &'static str| Outcome::Keep(Failure::new(kind, message));
    if (200..300).contains(&status) {
        return match parse_usage(body) {
            Some(windows) => Outcome::Windows(windows.into()),
            // A sign-in page redirected to arrives as a successful HTML reply.
            None if is_html => failed(FailureKind::StaleToken, KEY_REFUSED),
            None => failed(FailureKind::Parse, UNREAD),
        };
    }
    let error_type = serde_json::from_str::<Value>(body).ok().and_then(|reply| {
        reply
            .get("error")?
            .get("type")?
            .as_str()
            .map(str::to_string)
    });
    let asked = |kind| {
        Failure::new(
            kind,
            tr_message!("OpenCode Go usage request failed ({status})", status),
        )
    };
    match (status, error_type.as_deref()) {
        // Signed in, but not to the Go plan.
        (_, Some("EntitlementError")) => failed(FailureKind::NoSubscription, NO_SUBSCRIPTION),
        (401, _) | (_, Some("AuthError")) => failed(FailureKind::StaleToken, KEY_REFUSED),
        (429, _) => Outcome::Keep(asked(FailureKind::RateLimited)),
        _ => Outcome::Keep(asked(FailureKind::Server)),
    }
}

/// Asks for the usage of `key`'s Go plan, trying again only where opencode was
/// not reached.
async fn ask(reach: &Reach, key: &str) -> Result<Reply, NoReply> {
    let bearer = Zeroizing::new(format!("Bearer {key}"));
    let authorization = usage_http::secret_header(&bearer).ok_or(NoReply::Unreachable)?;
    let tries = async {
        let mut attempt = 1;
        loop {
            let headers = vec![
                (
                    HeaderName::from_static("authorization"),
                    authorization.clone(),
                ),
                (
                    HeaderName::from_static("accept"),
                    HeaderValue::from_static("application/json"),
                ),
            ];
            let reply = usage_http::get(
                &reach.http_client,
                &reach.executor,
                USAGE_URL,
                headers,
                MAX_BODY_BYTES,
                DEADLINE,
            )
            .await;
            if !matches!(reply, Err(NoReply::Unreachable)) || attempt == ATTEMPTS {
                return reply;
            }
            attempt += 1;
            reach.executor.timer(BETWEEN_ATTEMPTS).await;
        }
    };
    let timeout = async {
        reach.executor.timer(DEADLINE).await;
        Err(NoReply::TimedOut)
    };
    smol::future::or(tries, timeout).await
}

async fn key_usage(reach: &Reach, key: &str) -> Outcome {
    let failed = |kind, message| Outcome::Keep(Failure::new(kind, message));
    let reply = match ask(reach, key).await {
        Ok(reply) => reply,
        Err(NoReply::TooLarge) => return failed(FailureKind::Parse, UNREAD),
        Err(NoReply::TimedOut | NoReply::Unreachable) => {
            return failed(FailureKind::Network, UNREACHED);
        }
    };
    let status = reply.status.as_u16();
    match outcome_for_reply(status, reply.is_html, &String::from_utf8_lossy(&reply.body)) {
        Outcome::Keep(failure) if status == 429 => {
            let now = Utc::now();
            let wait = reply
                .retry_after
                .as_deref()
                .and_then(|value| retry_after::parse(value, now));
            Outcome::Keep(failure.retry_after(wait, now))
        }
        outcome => outcome,
    }
}

/// The key to ask with: the one saved in Zode, else OpenCode's own.
fn key(handed: &Handed) -> Result<Option<Secret>, Failure> {
    Ok(handed
        .secret(API_KEY, mark("OpenCode Go API key"))?
        .or_else(|| opencode_go_keys::of_opencode(&handed.machine)))
}

async fn read(reach: Reach, handed: Handed) -> Outcome {
    let key = match key(&handed) {
        Ok(key) => key,
        // What was read before may be of another key.
        Err(failure) => return Outcome::Clear(failure),
    };
    // Either can answer, so numbers are of the two together.
    let account = {
        let cookie = handed.secret(COOKIE, mark("OpenCode Go session cookie"));
        let text =
            |secret: Option<&Secret>| secret.map_or("", |secret| secret.as_str()).to_string();
        let cookie = cookie.ok().flatten();
        account_key(&[
            &Zeroizing::new(text(key.as_ref())),
            &Zeroizing::new(text(cookie.as_ref())),
            handed.options.opencode_go_workspace_id.trim(),
        ])
    };
    answer(&reach, &handed, key).await.of_account(account)
}

async fn answer(reach: &Reach, handed: &Handed, key: Option<Secret>) -> Outcome {
    let by_key = match &key {
        Some(key) => Some(key_usage(reach, key).await),
        None => None,
    };
    if let Some(Outcome::Windows(mut reading)) = by_key {
        reading.balance = Some(Balance::Unread(UnreadBalance::NotInReply));
        return Outcome::Windows(reading);
    }
    // The console is asked only where no key answers.
    let cookie = match handed.secret(COOKIE, mark("OpenCode Go session cookie")) {
        Ok(cookie) => cookie,
        Err(failure) => return by_key.unwrap_or(Outcome::Clear(failure)),
    };
    let Some(cookie) = cookie else {
        return by_key.unwrap_or(Outcome::Absent);
    };
    let workspace = &handed.options.opencode_go_workspace_id;
    match opencode_go_console::usage(reach, &cookie, workspace).await {
        Outcome::Windows(reading) => Outcome::Windows(reading),
        failed => match (by_key, failed) {
            (Some(Outcome::Keep(by_key)), Outcome::Keep(by_console)) => {
                Outcome::Keep(by_key.keeping_wait(Some(by_console)))
            }
            (by_key, by_console) => by_key.unwrap_or(by_console),
        },
    }
}

pub(crate) fn fetch(reach: Reach, handed: Handed) -> BoxFuture<'static, Outcome> {
    read(reach, handed).boxed()
}

#[cfg(test)]
#[path = "opencode_go_tests.rs"]
mod tests;
