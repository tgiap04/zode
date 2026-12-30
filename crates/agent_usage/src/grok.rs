//! Grok's quota, from the Grok CLI's sign-in and xAI's billing views, or from
//! the CLI itself for a sign-in made through Cursor.

use i18n::{mark, tr_message};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::Utc;
use futures::{FutureExt as _, future::BoxFuture};
use http_client::http::{HeaderName, HeaderValue};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind, Outcome, Reading,
    grok_auth::{self, Session},
    grok_billing::{self, Config},
    grok_cli::{self, Grok},
    retry_after,
    usage_agents::Reach,
    usage_http::{self, NoReply},
    usage_machine::{Handed, Machine},
};

const PROXY: &str = "https://cli-chat-proxy.grok.com/v1";
const DEADLINE: Duration = Duration::from_secs(10);
const BODY_LIMIT: usize = 64 * 1024;
const LAPSED: &str = mark(
    "Grok sign-in expired — run grok on the computer running Zode; sign in if \
                      prompted. No chat message is needed.",
);

pub(crate) fn fetch(reach: Reach, handed: Handed) -> BoxFuture<'static, Outcome> {
    async move { read(&reach, &handed).await }.boxed()
}

async fn read(reach: &Reach, handed: &Handed) -> Outcome {
    let machine = &handed.machine;
    let memory = &handed.memory.grok;
    let Some(program) = grok_cli::find(&machine.programs, memory, reach.executor.now()) else {
        return Outcome::Absent;
    };
    let home = home(machine);
    let mut sign_in = match grok_auth::read(&home, Utc::now()) {
        Ok(Some(sign_in)) => sign_in,
        Ok(None) => return Outcome::Absent,
        Err(failure) => return Outcome::Keep(failure),
    };
    let grok = Grok {
        program,
        home: &home,
        programs: &machine.programs,
        executor: &reach.executor,
        memory,
    };
    if sign_in.cursor_issued || sign_in.fresh_cursor.is_some() {
        if let Some(outcome) = grok.usage().await {
            // The CLI goes by the sign-in that is good.
            let asked = sign_in.fresh_cursor.as_ref().unwrap_or(&sign_in.session);
            return outcome.of_account(asked.account());
        }
        if sign_in.cursor_issued {
            return Outcome::Absent;
        }
    }
    if !sign_in.session.is_fresh(Utc::now())
        && grok.renew(&sign_in.session.token).await
        && let Ok(Some(renewed)) = grok_auth::read(&home, Utc::now())
        && !renewed.cursor_issued
        && renewed.session.is_fresh(Utc::now())
    {
        sign_in = renewed;
    }
    let account = sign_in.session.account();
    if !sign_in.session.is_fresh(Utc::now()) {
        return Outcome::Keep(Failure::new(FailureKind::DelegatedRefresh, LAPSED))
            .of_account(account);
    }
    billing(reach, machine, &sign_in.session)
        .await
        .unwrap_or_else(Outcome::Keep)
        .of_account(account)
}

/// `GROK_HOME`, where it is a full path, else `~/.grok`.
fn home(machine: &Machine) -> PathBuf {
    machine
        .variable("GROK_HOME")
        .map(|home| PathBuf::from(home.trim()))
        .filter(|home| home.is_absolute())
        .unwrap_or_else(|| Path::join(&machine.home, ".grok"))
}

/// The windows the billing views give. The credits view is asked first, and the
/// default view only where that one has nothing to show.
async fn billing(reach: &Reach, machine: &Machine, session: &Session) -> Result<Outcome, Failure> {
    let base = machine
        .variable("GROK_CLI_CHAT_PROXY_BASE_URL")
        .map(|base| base.trim().to_string())
        .filter(|base| !base.is_empty());
    let base = base.as_deref().unwrap_or(PROXY);
    let base = base.strip_suffix('/').unwrap_or(base);

    let credits = view(reach, &format!("{base}/billing?format=credits"), session).await?;
    let Some(credits) = grok_billing::config(&credits) else {
        return Ok(Outcome::Absent);
    };
    let tier = grok_billing::tier(&credits);
    // With no tier named, a percentage left out could be a free account's: the
    // default view is asked before nought is made of it.
    if (grok_billing::reports_percent(&credits) || tier.is_some())
        && let Some(weekly) = grok_billing::weekly(&credits)
    {
        return Ok(Outcome::Windows(Reading::from(vec![weekly])));
    }
    if let Some(monthly) = grok_billing::monthly(&credits) {
        return Ok(Outcome::Windows(Reading::from(vec![monthly])));
    }
    let fallback = view(reach, &format!("{base}/billing"), session).await?;
    let fallback = grok_billing::config(&fallback)
        .or_else(|| fallback.as_object().cloned())
        .unwrap_or_default();
    let monthly = grok_billing::monthly(&fallback);
    let weekly = if monthly.is_some() || grok_billing::reports_spend(&fallback) {
        None
    } else {
        grok_billing::weekly(&across(&credits, &fallback, tier))
    };
    let windows: Vec<_> = weekly.into_iter().chain(monthly).collect();
    Ok(if windows.is_empty() {
        Outcome::Absent
    } else {
        Outcome::Windows(Reading::from(windows))
    })
}

/// The credits view, with the cap, the spend and the tier it may only find in
/// the default view.
fn across(credits: &Config, fallback: &Config, tier: Option<String>) -> Config {
    let mut both = Config::new();
    for field in ["onDemandCap", "used"] {
        if let Some(value) = fallback.get(field) {
            both.insert(field.to_string(), value.clone());
        }
    }
    both.extend(credits.clone());
    match tier.or_else(|| grok_billing::tier(fallback)) {
        Some(tier) => both.insert("subscriptionTier".to_string(), Value::String(tier)),
        None => both.remove("subscriptionTier"),
    };
    both
}

async fn view(reach: &Reach, url: &str, session: &Session) -> Result<Value, Failure> {
    let unsent = || Failure::new(FailureKind::Network, mark("Grok usage request failed"));
    let bearer = Zeroizing::new(format!("Bearer {}", session.token.as_str()));
    let mut headers = vec![
        (
            HeaderName::from_static("authorization"),
            usage_http::secret_header(&bearer).ok_or_else(unsent)?,
        ),
        (
            HeaderName::from_static("x-xai-token-auth"),
            HeaderValue::from_static("xai-grok-cli"),
        ),
        (
            HeaderName::from_static("accept"),
            HeaderValue::from_static("application/json"),
        ),
    ];
    if let Some(user_id) = session.user_id.as_deref().filter(|id| !id.is_empty()) {
        headers.push((
            HeaderName::from_static("x-userid"),
            usage_http::secret_header(user_id).ok_or_else(unsent)?,
        ));
    }
    let reply = usage_http::get(
        &reach.http_client,
        &reach.executor,
        url,
        headers,
        BODY_LIMIT,
        DEADLINE,
    )
    .await
    .map_err(|no_reply| match no_reply {
        NoReply::TimedOut => {
            Failure::new(FailureKind::Network, mark("Grok usage request timed out"))
        }
        NoReply::Unreachable => unsent(),
        NoReply::TooLarge => unparsed(),
    })?;
    let status = reply.status.as_u16();
    match status {
        401 | 403 => Err(Failure::new(
            FailureKind::Unknown,
            tr_message!("Grok usage request unauthorized (HTTP {status})", status),
        )),
        200..=299 => serde_json::from_slice(&reply.body).map_err(|_| unparsed()),
        429 => {
            let now = Utc::now();
            let wait = reply
                .retry_after
                .as_deref()
                .and_then(|value| retry_after::parse(value, now));
            Err(Failure::new(
                FailureKind::RateLimited,
                tr_message!("Grok usage request failed (HTTP {status})", status),
            )
            .retry_after(wait, now))
        }
        _ => Err(Failure::new(
            FailureKind::Unknown,
            tr_message!("Grok usage request failed (HTTP {status})", status),
        )),
    }
}

fn unparsed() -> Failure {
    Failure::new(
        FailureKind::Parse,
        mark("Grok usage response could not be parsed"),
    )
}

#[cfg(test)]
#[path = "grok_tests.rs"]
mod tests;
