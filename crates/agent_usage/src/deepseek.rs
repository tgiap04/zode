//! DeepSeek's prepaid balance, asked with the user's API key. Ported from Orca's
//! `deepseek-fetcher.ts` (MIT).

use i18n::{mark, tr_message};
use std::time::Duration;

use chrono::Utc;
use futures::{FutureExt as _, future::BoxFuture};
use http_client::http::{HeaderName, HeaderValue};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::{
    Balance, Failure, FailureKind, Money, Outcome, Prepaid, PrepaidEntry, Reading, retry_after,
    usage_account_key::account_key,
    usage_agents::Reach,
    usage_balance::{currency_digits, shifted},
    usage_http::{self, NoReply, Reply},
    usage_machine::{Handed, one_line},
    usage_secrets::API_KEY,
};

pub(crate) const SECRETS: &[&str] = &[API_KEY];

const BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
const KEY_VARIABLE: &str = "DEEPSEEK_API_KEY";
const DEADLINE: Duration = Duration::from_secs(15);
const MAX_BODY: usize = 32 * 1024;
const MAX_CURRENCIES: usize = 8;
const MAX_AMOUNT_TEXT: usize = 64;

pub(crate) fn fetch(reach: Reach, handed: Handed) -> BoxFuture<'static, Outcome> {
    async move {
        let saved = match handed.secret(API_KEY, mark("DeepSeek API key")) {
            Ok(saved) => saved,
            // What was read before may be of another key.
            Err(failure) => return Outcome::Clear(failure),
        };
        let key = saved.or_else(|| {
            let value = handed.machine.variable(KEY_VARIABLE)?;
            one_line(&value)
        });
        let Some(key) = key else {
            return Outcome::Absent;
        };
        let answered = match balance(&reach, &key).await {
            Ok(prepaid) => Outcome::Windows(Reading {
                windows: Vec::new(),
                plan: None,
                balance: Some(Balance::Prepaid(prepaid)),
                ..Default::default()
            }),
            Err(failure) => Outcome::Keep(failure),
        };
        answered.of_account(account_key(&[&key]))
    }
    .boxed()
}

async fn balance(reach: &Reach, key: &str) -> Result<Prepaid, Failure> {
    let unsent = || {
        Failure::new(
            FailureKind::Network,
            mark("DeepSeek balance request failed"),
        )
    };
    let bearer = Zeroizing::new(format!("Bearer {key}"));
    let headers = vec![
        (
            HeaderName::from_static("authorization"),
            usage_http::secret_header(&bearer).ok_or_else(unsent)?,
        ),
        (
            HeaderName::from_static("accept"),
            HeaderValue::from_static("application/json"),
        ),
    ];
    let reply = usage_http::get(
        &reach.http_client,
        &reach.executor,
        BALANCE_URL,
        headers,
        MAX_BODY,
        DEADLINE,
    )
    .await
    .map_err(|no_reply| match no_reply {
        NoReply::TimedOut => Failure::new(
            FailureKind::Network,
            mark("DeepSeek balance request timed out"),
        ),
        NoReply::Unreachable => unsent(),
        NoReply::TooLarge => invalid(),
    })?;
    refused(&reply)?;
    parse(&reply.body).ok_or_else(invalid)
}

fn invalid() -> Failure {
    Failure::new(
        FailureKind::Parse,
        mark("DeepSeek returned an invalid balance payload"),
    )
}

fn refused(reply: &Reply) -> Result<(), Failure> {
    let status = reply.status.as_u16();
    Err(match status {
        200..=299 => return Ok(()),
        // A redirect is not followed, so it is no answer at all.
        300..=399 => Failure::new(
            FailureKind::Network,
            mark("DeepSeek balance request failed"),
        ),
        401 | 403 => Failure::new(
            FailureKind::StaleToken,
            mark("DeepSeek rejected the API key"),
        ),
        429 => {
            let now = Utc::now();
            let wait = reply
                .retry_after
                .as_deref()
                .and_then(|value| retry_after::parse(value, now));
            Failure::new(
                FailureKind::RateLimited,
                mark("DeepSeek balance request was rate-limited"),
            )
            .retry_after(wait, now)
        }
        _ => Failure::new(
            FailureKind::Server,
            tr_message!("DeepSeek balance service returned HTTP {status}", status),
        ),
    })
}

#[derive(Deserialize)]
struct Balances {
    is_available: bool,
    balance_infos: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    currency: String,
    total_balance: String,
    granted_balance: String,
    topped_up_balance: String,
}

/// An amount as DeepSeek writes it: digits, and at most one point among them.
fn amount(text: &str, currency: &str) -> Option<Money> {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    if text.len() > MAX_AMOUNT_TEXT || unsigned.ends_with('.') {
        return None;
    }
    let exponent = currency_digits(currency);
    Some(Money {
        minor: shifted(text, exponent)?,
        exponent,
        currency: currency.to_string().into(),
    })
}

fn parse(body: &[u8]) -> Option<Prepaid> {
    let reply: Balances = serde_json::from_slice(body).ok()?;
    if reply.balance_infos.len() > MAX_CURRENCIES {
        return None;
    }
    let mut entries: Vec<PrepaidEntry> = Vec::new();
    for row in &reply.balance_infos {
        let currency = row.currency.trim().to_ascii_uppercase();
        let is_code = currency.len() == 3 && currency.bytes().all(|byte| byte.is_ascii_uppercase());
        if !is_code || entries.iter().any(|entry| entry.total.currency == currency) {
            return None;
        }
        entries.push(PrepaidEntry {
            total: amount(&row.total_balance, &currency)?,
            granted: amount(&row.granted_balance, &currency)?,
            topped_up: amount(&row.topped_up_balance, &currency)?,
        });
    }
    if reply.is_available && entries.is_empty() {
        return None;
    }
    // A fixed order, so that two currencies never change places between reads.
    entries.sort_by_key(|entry| {
        let currency = entry.total.currency.clone();
        let rank = match currency.as_ref() {
            "USD" => 0,
            "CNY" => 1,
            _ => 2,
        };
        (rank, currency)
    });
    Some(Prepaid {
        available: reply.is_available,
        entries,
    })
}

#[cfg(test)]
#[path = "deepseek_tests.rs"]
mod tests;
