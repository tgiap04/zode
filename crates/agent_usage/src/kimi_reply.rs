//! What Kimi Code's `usages` answer says, as windows.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::{UsageWindow, WindowKind};

const SESSION_MINUTES: f64 = 300.0;
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// A number, or a text that is one. Blank is not nought.
fn number(value: &Value) -> Option<f64> {
    let number = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    };
    number.filter(|number: &f64| number.is_finite())
}

fn field(object: &Value, name: &str) -> Option<f64> {
    number(object.get(name)?)
}

fn window(fraction: f64, reset: Option<&Value>, kind: WindowKind) -> UsageWindow {
    UsageWindow {
        percent: (fraction * 100.0).clamp(0.0, 100.0).round() as u8,
        resets_at: reset
            .and_then(Value::as_str)
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&Utc)),
        label: None,
        kind,
        short_of_full: false,
    }
}

/// A limit with what is used of it, or what is left.
fn counted(detail: &Value, kind: WindowKind) -> Option<UsageWindow> {
    let limit = field(detail, "limit").filter(|limit| *limit > 0.0)?;
    let used = field(detail, "used")
        .or_else(|| field(detail, "remaining").map(|remaining| limit - remaining))?;
    let reset = detail
        .get("resetTime")
        .filter(|reset| !reset.is_null())
        .or_else(|| detail.get("resetAt"));
    Some(window(used / limit, reset, kind))
}

/// How long a limit's window runs, five hours where it does not say.
fn minutes(limit: &Value) -> f64 {
    let Some(window) = limit.get("window") else {
        return SESSION_MINUTES;
    };
    let Some(duration) = field(window, "duration") else {
        return SESSION_MINUTES;
    };
    let unit = window
        .get("timeUnit")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_uppercase();
    if unit.contains("MINUTE") {
        duration
    } else if unit.contains("HOUR") {
        duration * 60.0
    } else if unit.contains("DAY") {
        duration * 60.0 * 24.0
    } else if unit.contains("SECOND") {
        (duration / 60.0).round()
    } else {
        duration
    }
}

/// The limit nearest five hours, the first of two as near.
fn session(data: &Value) -> Option<UsageWindow> {
    let mut nearest: Option<(f64, UsageWindow)> = None;
    for limit in data.get("limits").and_then(Value::as_array)? {
        let minutes = minutes(limit);
        let kind = if minutes == SESSION_MINUTES {
            WindowKind::Session
        } else {
            WindowKind::Span(Duration::from_secs((minutes * 60.0).max(0.0) as u64))
        };
        let Some(window) = limit.get("detail").and_then(|detail| counted(detail, kind)) else {
            continue;
        };
        let distance = (minutes - SESSION_MINUTES).abs();
        if nearest.as_ref().is_none_or(|(held, _)| distance < *held) {
            nearest = Some((distance, window));
        }
    }
    nearest.map(|(_, window)| window)
}

/// The month's pool, reported as a share of one.
fn monthly(data: &Value) -> Option<UsageWindow> {
    let total = data.get("usages")?.get("limit_month_total")?;
    let fraction = field(total, "used_ratio")?;
    Some(window(
        fraction,
        total.get("reset_time"),
        WindowKind::Span(MONTH),
    ))
}

pub(crate) fn windows(data: &Value) -> Vec<UsageWindow> {
    let weekly = data
        .get("usage")
        .and_then(|usage| counted(usage, WindowKind::Weekly));
    [session(data), weekly, monthly(data)]
        .into_iter()
        .flatten()
        .collect()
}
