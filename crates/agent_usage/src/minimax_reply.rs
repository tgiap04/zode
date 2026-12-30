//! What MiniMax's two usage addresses answer. Ported from Orca's
//! `minimax-fetcher-parse.ts` and `minimax-fetcher-data.ts` (MIT).

use chrono::{DateTime, TimeDelta, Utc};
use i18n::{Message, mark, tr_message};
use serde_json::Value;

use crate::{
    Failure, FailureKind, UsageWindow, WindowKind, retry_after, usage_http::Reply,
    usage_outside_text::first_line_without,
};

/// The credential a request was made with, which is what an expired one names.
#[derive(Clone, Copy)]
pub(crate) enum Sent {
    ApiKey,
    Cookie,
}

impl Sent {
    fn expired(self) -> Failure {
        let called = match self {
            Self::ApiKey => mark("API key"),
            Self::Cookie => mark("session cookie"),
        };
        Failure::new(
            FailureKind::StaleToken,
            tr_message!(
                "MiniMax {called} expired. Replace it in Settings.",
                called = Message::from(called)
            ),
        )
    }
}

fn refusal(status: u16) -> Message {
    tr_message!("MiniMax usage fetch failed ({status})", status)
}

pub(crate) fn invalid() -> Failure {
    Failure::new(FailureKind::Parse, mark("Invalid MiniMax usage response"))
}

/// The windows of the first of `models` the reply tells of, or of the only
/// model in it. `redact` takes what was sent out of the server's own words.
pub(crate) fn windows(
    reply: &Reply,
    sent: Sent,
    models: &str,
    redact: impl Fn(&str) -> String,
) -> Result<Vec<UsageWindow>, Failure> {
    match reply.status.as_u16() {
        200..=299 => {}
        401 | 403 => return Err(sent.expired()),
        429 => {
            let now = Utc::now();
            let wait = reply
                .retry_after
                .as_deref()
                .and_then(|value| retry_after::parse(value, now));
            return Err(Failure::new(FailureKind::RateLimited, refusal(429)).retry_after(wait, now));
        }
        status => return Err(Failure::new(FailureKind::Server, refusal(status))),
    }
    let payload: Value = serde_json::from_slice(&reply.body).map_err(|_| invalid())?;
    if !payload.is_object() {
        return Err(invalid());
    }
    let status = payload.get("base_resp");
    if let Some(code) = status.and_then(|status| status.get("status_code"))
        && code.as_f64() != Some(0.0)
    {
        // How the two addresses say that the credential has lapsed.
        if matches!(code.as_f64(), Some(code) if code == 1004.0 || code == 1016.0) {
            return Err(sent.expired());
        }
        let message = status
            .and_then(|status| status.get("status_msg")?.as_str())
            .unwrap_or(mark("MiniMax returned an error"));
        return Err(Failure::new(
            FailureKind::UsageUnavailable,
            first_line_without(message, redact),
        ));
    }

    let now = Utc::now();
    let told: Vec<_> = payload
        .get("model_remains")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| model(item, now))
        .collect();
    let mut preferred: Vec<_> = models
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    if preferred.is_empty() {
        preferred.push("general");
    }
    let chosen = preferred
        .iter()
        .find_map(|preferred| told.iter().find(|(name, _)| name == preferred))
        .or_else(|| told.first().filter(|_| told.len() == 1));
    chosen.map(|(_, windows)| windows.clone()).ok_or_else(|| {
        Failure::new(
            FailureKind::UsageUnavailable,
            mark("MiniMax usage data for the configured model was not found"),
        )
    })
}

/// A number, or one written as text, with or without a percent sign.
fn number(item: &Value, name: &str) -> Option<f64> {
    let value = item.get(name)?;
    let number = match value.as_str() {
        Some(text) => text.trim().trim_end_matches('%').parse().ok()?,
        None => value.as_f64()?,
    };
    number.is_finite().then_some(number)
}

/// How much of a window is used: what is told to remain, else the used share of
/// the told total. A negative figure stands for none.
fn used(item: &Value, window: &str) -> Option<u8> {
    let figure = |what| number(item, &format!("current_{window}_{what}_percent"));
    let percent = match figure("remaining").filter(|remaining| *remaining >= 0.0) {
        Some(remaining) => 100.0 - remaining,
        None => {
            let used = figure("used").filter(|used| *used >= 0.0)?;
            let total = figure("total").unwrap_or(100.0);
            if total < 0.0 {
                return None;
            }
            // An unlimited window tells a total of nothing.
            used / if total > 0.0 { total } else { 100.0 } * 100.0
        }
    };
    Some(percent.round().clamp(0.0, 100.0) as u8)
}

fn instant(milliseconds: f64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(milliseconds as i64)
}

fn model(item: &Value, now: DateTime<Utc>) -> Option<(String, Vec<UsageWindow>)> {
    let name = item.get("model_name")?.as_str()?;
    if name.is_empty() {
        return None;
    }
    let name = name.to_string();
    let window = |kind, percent, resets_at| UsageWindow {
        percent,
        resets_at,
        label: None,
        kind,
        short_of_full: false,
    };
    number(item, "start_time")?;
    let ends = number(item, "end_time")?;
    let session = window(WindowKind::Session, used(item, "interval")?, instant(ends));
    let weekly = used(item, "weekly").map(|percent| {
        let resets_at = number(item, "weekly_end_time")
            .filter(|end| *end > 0.0)
            .and_then(instant)
            .or_else(|| {
                let left = number(item, "weekly_remains_time").filter(|left| *left >= 0.0)?;
                now.checked_add_signed(TimeDelta::try_milliseconds(left as i64)?)
            });
        window(WindowKind::Weekly, percent, resets_at)
    });
    Some((name, std::iter::once(session).chain(weekly).collect()))
}
