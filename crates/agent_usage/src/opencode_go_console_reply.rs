//! What is taken from a pasted cookie header and from the console's replies.

use std::{sync::LazyLock, time::Duration};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{Money, UsageWindow, WindowKind, usage_balance::rescale, usage_secrets::Secret};

/// The cookies that sign into opencode.ai. No other of a pasted header is sent.
const SIGN_IN_COOKIES: [&str; 3] = ["auth", "__Host-auth", "__Host-console_session"];
const MAX_WORKSPACES: usize = 10;
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The largest whole number every reader of JSON keeps exactly.
const MAX_EXACT: u64 = (1 << 53) - 1;
/// A hundred million micro-cents make a dollar.
const BALANCE_EXPONENT: u8 = 8;

/// The sign-in cookies of what was pasted: a whole `Cookie` header, or the
/// value of `auth` by itself. `None` where it holds none.
pub(crate) fn auth_cookie(pasted: &str) -> Option<Secret> {
    let pasted = pasted.trim();
    let named = pasted.contains(';')
        || SIGN_IN_COOKIES.iter().any(|name| {
            pasted
                .split_once('=')
                .is_some_and(|(written, _)| written.eq_ignore_ascii_case(name))
        });
    let bare = pasted.starts_with("Fe26.2**")
        || pasted
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || ".-_".contains(letter));
    // Sized at once, so that no copy is left behind by growing.
    let mut header = Zeroizing::new(String::with_capacity(pasted.len() * 2 + 8));
    if !named && bare && !pasted.is_empty() {
        header.push_str("auth=");
        header.push_str(pasted);
        return Some(header);
    }
    for pair in pasted.split([';', '\r', '\n']) {
        let Some((name, value)) = pair.trim().split_once('=') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if value.is_empty() || !SIGN_IN_COOKIES.contains(&name) {
            continue;
        }
        if !header.is_empty() {
            header.push_str("; ");
        }
        header.push_str(name);
        header.push('=');
        header.push_str(value);
    }
    (!header.is_empty()).then_some(header)
}

/// Whether `text` names a workspace, and so may go in a header.
pub(crate) fn is_workspace_id(text: &str) -> bool {
    ["org_", "wrk_", "wk_"]
        .iter()
        .filter_map(|prefix| text.strip_prefix(prefix))
        .any(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// The workspaces a listing names, each once. The listing is script, not JSON.
pub(crate) fn workspace_ids(listing: &str) -> Vec<String> {
    static ID: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"\bid\s*:\s*["']((?:org|wrk|wk)_[a-zA-Z0-9]+)["']"#)
            .inspect_err(|error| log::error!("opencode go usage: {error}"))
            .ok()
    });
    let mut found: Vec<String> = Vec::new();
    let Some(pattern) = ID.as_ref() else {
        return found;
    };
    for id in pattern
        .captures_iter(listing)
        .filter_map(|captures| captures.get(1))
    {
        if !found.iter().any(|known| known == id.as_str()) {
            found.push(id.as_str().to_string());
        }
        if found.len() == MAX_WORKSPACES {
            break;
        }
    }
    found
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Usage(Vec<UsageWindow>),
    /// The workspace says it has no plan.
    NoPlan,
    Unread,
}

/// A number the console may write as text.
fn number(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|number| number.is_finite())
}

fn window(meter: Option<&Value>, kind: WindowKind) -> Option<UsageWindow> {
    let meter = meter?;
    let used = number(meter.get("usedMicroCents"))?;
    let limit = number(meter.get("limitMicroCents")).filter(|limit| *limit > 0.0)?;
    let resets_at = meter
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    Some(UsageWindow {
        percent: (used / limit * 100.0).round().clamp(0.0, 100.0) as u8,
        resets_at,
        label: None,
        kind,
        short_of_full: false,
    })
}

pub(crate) fn status(body: &[u8]) -> Status {
    let Ok(reply) = serde_json::from_slice::<Value>(body) else {
        return Status::Unread;
    };
    if reply.is_null()
        || (reply.get("access").is_some_and(Value::is_null) && reply.get("error").is_none())
    {
        return Status::NoPlan;
    }
    let windows = || {
        let meters = reply.get("access")?.get("meters")?;
        let session = window(meters.get("fiveHour"), WindowKind::Session)?;
        let weekly = window(meters.get("week"), WindowKind::Weekly)?;
        let mut windows = vec![session, weekly];
        windows.extend(window(meters.get("month"), WindowKind::Span(MONTH)));
        Some(windows)
    };
    windows().map_or(Status::Unread, Status::Usage)
}

/// The prepaid balance of a billing reply, in whole cents.
pub(crate) fn zen_balance(body: &[u8]) -> Option<Money> {
    let reply: Value = serde_json::from_slice(body).ok()?;
    let text = |name| reply.get(name).and_then(Value::as_str);
    if text("billingMode") != Some("prepaid") || text("mode") != Some("pay-as-you-go") {
        return None;
    }
    let micro_cents = text("balanceMicroCents")?;
    let digits = micro_cents.strip_prefix('-').unwrap_or(micro_cents);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let micro_cents: i64 = micro_cents.parse().ok()?;
    if micro_cents.unsigned_abs() > MAX_EXACT {
        return None;
    }
    Some(Money {
        minor: i64::try_from(rescale(micro_cents, BALANCE_EXPONENT, 2)).ok()?,
        exponent: 2,
        currency: "USD".into(),
    })
}
