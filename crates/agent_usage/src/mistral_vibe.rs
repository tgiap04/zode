//! Mistral Vibe's monthly budget, asked with the API key or the browser
//! sign-in the Vibe CLI uses. Vibe alone renews that sign-in.

use i18n::{mark, tr_message};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::{FutureExt as _, future::BoxFuture};
use http_client::http::{HeaderName, HeaderValue};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind, Outcome, Reading, UsageWindow, WindowKind,
    mistral_vibe_credentials::{self, Credential},
    retry_after,
    usage_agents::Reach,
    usage_http::{self, NoReply},
    usage_keyring::{Through, Unreadable},
    usage_machine::Handed,
    usage_reading::AccountKey,
};

const BUDGET_URL: &str = "https://api.mistral.ai/v1/billing/budget";
const DEADLINE: Duration = Duration::from_secs(10);
const BODY_LIMIT: usize = 64 * 1024;
/// Vibe takes a token for stale this long before it expires.
const SKEW_SECONDS: f64 = 30.0;
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const RUN_VIBE: &str = mark("Mistral Vibe session expired — run vibe, then retry usage.");
const KEYRING_UNREADABLE: &str = mark("Unable to read the Mistral Vibe keyring");
const MACOS_SIGN_IN: &str = mark(
    "Signed in to Mistral Vibe with a browser login, which Zode cannot \
                             read on macOS without a Keychain prompt. Set MISTRAL_API_KEY or \
                             sign in to Vibe with an API key.",
);

pub(crate) fn fetch(reach: Reach, handed: Handed) -> BoxFuture<'static, Outcome> {
    async move {
        let through = Through {
            programs: &handed.machine.programs,
            prompts: &handed.prompts,
            executor: &reach.executor,
        };
        let credential =
            mistral_vibe_credentials::read(&handed.machine, &handed.memory.vibe, &through).await;
        let credential = match credential {
            Ok(Some(credential)) => credential,
            Ok(None) => return Outcome::Absent,
            Err(Unreadable) => {
                return Outcome::Keep(Failure::new(
                    FailureKind::KeychainUnavailable,
                    KEYRING_UNREADABLE,
                ));
            }
        };
        // Known before anything else, so that a change of account forgets the
        // other's numbers even where the new one cannot be read.
        let account = account(&credential);
        match budget(&reach, &credential).await {
            Ok(Some(window)) => {
                let mut reading = Reading::from(vec![window]);
                reading.account = Some(account);
                Outcome::Windows(reading)
            }
            Ok(None) => Outcome::Absent,
            Err(failure) => Outcome::Keep(failure.of_account(account)),
        }
    }
    .boxed()
}

fn account(credential: &Credential) -> AccountKey {
    let mut hash = Sha256::new();
    match credential {
        Credential::ApiKey(key) => hash.update(key.as_bytes()),
        Credential::Oidc {
            organization_id,
            workspace_id,
            ..
        } => hash.update(format!("{organization_id}|{workspace_id}")),
        Credential::OidcWithoutTenant => hash.update("unidentified:oidc-without-tenant"),
        Credential::OidcUnreadable => hash.update("unidentified:oidc-unreadable"),
    }
    <[u8; 32]>::from(hash.finalize()).into()
}

/// The month's window, `None` for an account with no Vibe budget.
async fn budget(reach: &Reach, credential: &Credential) -> Result<Option<UsageWindow>, Failure> {
    let failed = |kind: FailureKind| Failure::new(kind, mark("Mistral Vibe usage request failed"));
    let lapsed = || Failure::new(FailureKind::DelegatedRefresh, RUN_VIBE);
    let secret =
        |value: &str| usage_http::secret_header(value).ok_or_else(|| failed(FailureKind::Unknown));
    let mut headers = vec![(
        HeaderName::from_static("accept"),
        HeaderValue::from_static("application/json"),
    )];
    let (bearer, oidc) = match credential {
        Credential::OidcUnreadable => {
            return Err(Failure::new(
                FailureKind::KeychainUnavailable,
                MACOS_SIGN_IN,
            ));
        }
        Credential::OidcWithoutTenant => return Err(lapsed()),
        Credential::ApiKey(key) => (key, false),
        Credential::Oidc {
            id_token,
            expires_at,
            organization_id,
            workspace_id,
        } => {
            let now = Utc::now().timestamp_millis() as f64 / 1000.0;
            if expires_at.is_some_and(|expires_at| expires_at - now <= SKEW_SECONDS) {
                return Err(lapsed());
            }
            headers.push((
                HeaderName::from_static("x-external-organization-id"),
                secret(organization_id)?,
            ));
            headers.push((
                HeaderName::from_static("x-external-workspace-id"),
                secret(workspace_id)?,
            ));
            (id_token, true)
        }
    };
    let bearer = Zeroizing::new(format!("Bearer {}", bearer.as_str()));
    headers.push((HeaderName::from_static("authorization"), secret(&bearer)?));

    let reply = usage_http::get(
        &reach.http_client,
        &reach.executor,
        BUDGET_URL,
        headers,
        BODY_LIMIT,
        DEADLINE,
    )
    .await
    .map_err(|no_reply| match no_reply {
        NoReply::TimedOut | NoReply::Unreachable => failed(FailureKind::Network),
        NoReply::TooLarge => failed(FailureKind::Parse),
    })?;
    let status = reply.status.as_u16();
    let refused = |kind: FailureKind| {
        Failure::new(
            kind,
            tr_message!("Mistral Vibe usage request failed (HTTP {status})", status),
        )
    };
    match status {
        200..=299 => {}
        401 if oidc => return Err(lapsed()),
        401 => {
            return Err(Failure::new(
                FailureKind::StaleToken,
                mark("Mistral API key was rejected (HTTP 401)"),
            ));
        }
        403 => {
            return Err(Failure::new(
                FailureKind::MissingScope,
                mark("Mistral Vibe usage needs permission to view organization usage"),
            ));
        }
        404 => return Ok(None),
        429 => {
            let now = Utc::now();
            let wait = reply
                .retry_after
                .as_deref()
                .and_then(|value| retry_after::parse(value, now));
            return Err(Failure::new(
                FailureKind::RateLimited,
                mark("Mistral Vibe usage request was rate limited"),
            )
            .retry_after(wait, now));
        }
        500.. => return Err(refused(FailureKind::Server)),
        _ => return Err(refused(FailureKind::Unknown)),
    }
    let data: Value =
        serde_json::from_slice(&reply.body).map_err(|_| failed(FailureKind::Parse))?;
    monthly(&data).ok_or_else(|| {
        Failure::new(
            FailureKind::Parse,
            mark("Mistral Vibe usage response was invalid"),
        )
    })
}

/// `None` where the answer is not one, `Some(None)` where it holds no budget.
fn monthly(data: &Value) -> Option<Option<UsageWindow>> {
    let budget = match data.as_object()?.get("vibe_budget") {
        None | Some(Value::Null) => return Some(None),
        Some(budget) => budget.as_object()?,
    };
    let used = budget.get("usage_percentage")?.as_f64()?;
    if budget.get("initial_budget")?.as_f64()? <= 0.0 {
        return Some(None);
    }
    let resets_at: Option<DateTime<Utc>> = budget
        .get("reset_at")
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    Some(Some(UsageWindow {
        percent: used.clamp(0.0, 100.0).round() as u8,
        resets_at,
        label: None,
        kind: WindowKind::Span(MONTH),
        short_of_full: false,
    }))
}

#[cfg(test)]
#[path = "mistral_vibe_tests.rs"]
mod tests;
